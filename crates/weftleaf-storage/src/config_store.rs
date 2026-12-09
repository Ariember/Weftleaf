use std::collections::BTreeSet;
use std::path::Path;

use weftleaf_core::{ConfigLoadOutcome, CoreError, ErrorCode, UserConfig};

const KNOWN_CONFIG_KEYS: &[&str] = &[
    "language",
    "theme",
    "theme_preset",
    "ui_font_size",
    "ui_zoom",
    "ui_font_family",
    "text_font_family",
    "mono_font_family",
    "quick_font_size_adjustment",
    "default_view_mode",
    "inspector_open",
    "editor_font_size",
    "editor_line_height",
    "editor_line_numbers",
    "editor_soft_wrap",
    "editor_tab_size",
    "preview_font_size",
    "preview_line_height",
    "preview_max_width",
    "preview_code_line_numbers",
    "preview_load_remote_images",
    "auto_save_file",
    "auto_save_delay_ms",
    "sync_filename_with_title",
    "recovery_drafts_enabled",
    "close_to_tray",
    "inbox_folder",
    "global_quick_capture_enabled",
    "global_quick_capture_hotkey",
    "idle_shutdown_secs",
    "update_auto_mode",
    "update_download_source",
    "update_last_checked_unix_secs",
    "last_vault_path",
    "memory_root_dir",
    "memory_enabled",
    "allowed_project_roots",
    "window_width",
    "window_height",
    "sidebar_open",
    "graph",
    "shortcuts",
    "vault_favorites",
];

/// Loads TOML user configuration and explicitly surfaces unknown keys instead of silently ignoring them.
pub fn load_config(path: &Path) -> Result<ConfigLoadOutcome, CoreError> {
    if !path.exists() {
        return Ok(ConfigLoadOutcome {
            config: UserConfig::default(),
            unknown_keys: Vec::new(),
        });
    }

    let text = std::fs::read_to_string(path).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("failed to read user configuration: {err}"),
        )
    })?;

    let raw_value: toml::Value = toml::from_str(&text).map_err(|err| {
        CoreError::new(
            ErrorCode::UnsupportedEncoding,
            format!("invalid TOML in config.toml: {err}"),
        )
    })?;

    let known: BTreeSet<&str> = KNOWN_CONFIG_KEYS.iter().copied().collect();
    let mut unknown_keys = Vec::new();
    if let Some(table) = raw_value.as_table() {
        for key in table.keys() {
            if !known.contains(key.as_str()) {
                unknown_keys.push(key.clone());
            }
        }
    }

    let mut config: UserConfig = toml::from_str(&text).map_err(|err| {
        CoreError::new(
            ErrorCode::UnsupportedEncoding,
            format!("failed to parse config.toml values: {err}"),
        )
    })?;
    config.sanitize();

    Ok(ConfigLoadOutcome {
        config,
        unknown_keys,
    })
}

/// Persists TOML user configuration safely via same-directory temp file and replacement.
pub fn save_config(path: &Path, config: &UserConfig) -> Result<(), CoreError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to create config directory: {err}"),
            )
        })?;
    }

    let sanitized = config.sanitized();
    let serialized = toml::to_string_pretty(&sanitized).map_err(|err| {
        CoreError::new(
            ErrorCode::Internal,
            format!("failed to serialize user configuration: {err}"),
        )
    })?;

    let tmp_name = format!(".config-{}.tmp", uuid::Uuid::new_v4());
    let tmp_path = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(tmp_name);

    {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp_path).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to create temporary config file: {err}"),
            )
        })?;
        file.write_all(serialized.as_bytes()).map_err(|err| {
            CoreError::new(
                ErrorCode::Internal,
                format!("failed to write temporary config file: {err}"),
            )
        })?;
        file.sync_all().map_err(|err| {
            CoreError::new(
                ErrorCode::Internal,
                format!("failed to sync temporary config file: {err}"),
            )
        })?;
    }

    if path.exists() {
        let bak_path = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!(".config-{}.bak", uuid::Uuid::new_v4()));
        crate::safe_replace::replace_existing_file_with_backup(
            path,
            &tmp_path,
            &bak_path,
            weftleaf_core::OperationId::new(),
        )?;
        let _ = std::fs::remove_file(&bak_path);
    } else {
        std::fs::rename(&tmp_path, path).map_err(|err| {
            let _ = std::fs::remove_file(&tmp_path);
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to move new config.toml into place: {err}"),
            )
        })?;
        let _ = crate::safe_replace::sync_parent_dir(path);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_unknown_keys_without_silently_ignoring_them() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            "theme = \"dark\"\nfuture_unimplemented_flag = true\n",
        )
        .unwrap();

        let loaded = load_config(&cfg_path).unwrap();
        assert_eq!(loaded.config.theme, "dark");
        assert_eq!(loaded.unknown_keys, vec!["future_unimplemented_flag"]);
    }

    #[test]
    fn roundtrips_full_user_config_with_zero_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let original = UserConfig {
            theme: "dark".to_string(),
            theme_preset: "pine".to_string(),
            ui_font_size: 15.0,
            ui_zoom: 1.15,
            ui_font_family: Some("Segoe UI".to_string()),
            text_font_family: Some("Microsoft YaHei UI".to_string()),
            mono_font_family: Some("Cascadia Mono".to_string()),
            quick_font_size_adjustment: true,
            default_view_mode: "reading".to_string(),
            inspector_open: true,
            editor_font_size: 18.0,
            editor_line_height: 1.8,
            editor_line_numbers: false,
            editor_soft_wrap: false,
            editor_tab_size: 2,
            preview_font_size: 17.0,
            preview_line_height: 1.9,
            preview_max_width: 920.0,
            preview_code_line_numbers: false,
            preview_load_remote_images: true,
            auto_save_file: true,
            auto_save_delay_ms: 3000,
            recovery_drafts_enabled: false,
            close_to_tray: false,
            idle_shutdown_secs: 300,
            update_auto_mode: "ask_before_download".to_string(),
            update_download_source: "github".to_string(),
            update_last_checked_unix_secs: Some(1_796_370_000),
            last_vault_path: Some("E:/notes".to_string()),
            memory_root_dir: Some("E:/weftleaf-memory".to_string()),
            memory_enabled: true,
            allowed_project_roots: vec!["E:/code".to_string()],
            window_width: Some(1360.0),
            window_height: Some(860.0),
            sidebar_open: false,
            graph: weftleaf_core::GraphSettings {
                show_tags: true,
                show_attachments: true,
                existing_only: true,
                show_orphans: false,
                color_groups: vec![weftleaf_core::GraphColorGroup {
                    query: "path:notes".to_string(),
                    color: "#3B82F6".to_string(),
                }],
                show_arrows: true,
                text_opacity: 0.45,
                node_size: 1.35,
                link_thickness: 1.5,
                center_force: 0.62,
                repel_force: 12.5,
                link_force: 0.85,
                link_distance: 240.0,
            },
            shortcuts: weftleaf_core::ShortcutSettings {
                enabled: false,
                overrides: std::collections::BTreeMap::from([
                    (
                        "save_document".to_string(),
                        vec!["ctrl-shift-s".to_string()],
                    ),
                    ("insert_bold".to_string(), vec!["ctrl-shift-b".to_string()]),
                    ("toggle_graph".to_string(), vec![]),
                ]),
            },
            vault_favorites: std::collections::BTreeMap::from([(
                r"\\?\E:\Notes\知识库".to_string(),
                vec![
                    "信息论与编码/平均互信息.md".to_string(),
                    "index.md".to_string(),
                ],
            )]),
            ..UserConfig::default()
        };

        save_config(&cfg_path, &original).unwrap();
        let loaded = load_config(&cfg_path).unwrap();
        assert!(
            loaded.unknown_keys.is_empty(),
            "expected all serialized keys to be known, got {:?}",
            loaded.unknown_keys
        );
        assert_eq!(loaded.config, original);
    }
}

use std::collections::BTreeSet;
use std::path::Path;

use weftleaf_core::{ConfigLoadOutcome, CoreError, ErrorCode, UserConfig};

const KNOWN_CONFIG_KEYS: &[&str] = &[
    "language",
    "theme",
    "auto_save_file",
    "recovery_drafts_enabled",
    "idle_shutdown_secs",
    "last_vault_path",
    "window_width",
    "window_height",
    "sidebar_open",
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

    let config: UserConfig = toml::from_str(&text).map_err(|err| {
        CoreError::new(
            ErrorCode::UnsupportedEncoding,
            format!("failed to parse config.toml values: {err}"),
        )
    })?;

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

    let serialized = toml::to_string_pretty(config).map_err(|err| {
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
        crate::win_replace::replace_existing_file_with_backup(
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
}

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserConfig {
    pub language: String,
    pub theme: String,
    pub auto_save_file: bool,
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
            auto_save_file: false,
            recovery_drafts_enabled: true,
            idle_shutdown_secs: 60,
            last_vault_path: None,
            window_width: None,
            window_height: None,
            sidebar_open: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigLoadOutcome {
    pub config: UserConfig,
    pub unknown_keys: Vec<String>,
}

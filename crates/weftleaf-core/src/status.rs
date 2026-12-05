use serde::{Deserialize, Serialize};

use crate::model::{DaemonInstanceId, IndexState};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthInfo {
    pub ok: bool,
    pub daemon_instance_id: DaemonInstanceId,
    pub version: String,
    pub protocol_version: u32,
    pub pid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub daemon_instance_id: DaemonInstanceId,
    pub version: String,
    pub protocol_version: u32,
    pub pid: u32,
    pub profile_dir: String,
    pub uptime_secs: u64,
    pub active_clients: u32,
    pub pending_operations: u32,
    pub idle_shutdown_secs: u64,
    #[serde(default)]
    pub tray_active: bool,
    pub index_state: IndexState,
    #[serde(default)]
    pub index_generation: u64,
    #[serde(default)]
    pub indexed_sources: u64,
    #[serde(default)]
    pub pending_index_jobs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticsReport {
    pub app_version: String,
    pub protocol_version: u32,
    pub platform: String,
    pub arch: String,
    pub profile_dir: String,
    pub pipe_name: String,
    pub daemon_connected: bool,
    pub daemon_status: Option<DaemonStatus>,
    pub state_db_schema_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_db_schema_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_state: Option<IndexState>,
    pub recoverable_warnings: Vec<String>,
}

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
    pub index_state: IndexState,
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
    pub recoverable_warnings: Vec<String>,
}

use serde::{Deserialize, Serialize};

use crate::model::VaultId;

/// Hidden metadata folder created at the root of every registered Weftleaf vault.
pub const VAULT_MARKER_DIR: &str = ".weftleaf";
/// JSON manifest file inside [`VAULT_MARKER_DIR`] marking a folder as a Weftleaf vault.
pub const VAULT_MANIFEST_FILE: &str = "vault.json";
/// Current schema version for `<vault>/.weftleaf/vault.json`.
pub const VAULT_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Lightweight vault marker manifest written to `<vault>/.weftleaf/vault.json`.
///
/// Derived SQLite indexes and persistent application state remain in the OS local
/// app-data profile directory per ADR-004 so synced vaults never hold SQLite locks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultManifest {
    pub schema_version: u32,
    pub app: String,
    pub vault_id: VaultId,
    pub display_name: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Request to create a new local vault subfolder inside an existing parent directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateVaultRequest {
    pub parent_dir: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSummary {
    pub vault_id: VaultId,
    pub root_path: String,
    pub display_name: String,
    pub available: bool,
    #[serde(default)]
    pub has_marker: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectoryEntryKind {
    Directory,
    MarkdownFile,
    OtherFile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryEntry {
    pub relative_path: String,
    pub name: String,
    pub kind: DirectoryEntryKind,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_unix_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_unix_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryListing {
    pub vault_id: VaultId,
    pub relative_dir: String,
    pub entries: Vec<DirectoryEntry>,
    pub total_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
}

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

/// Maximum top-level external paths accepted in a single drag-and-drop import request.
pub const MAX_IMPORT_SOURCES: usize = 64;
/// Maximum total files copied in a single import request (including recursive folders).
pub const MAX_IMPORT_TOTAL_FILES: usize = 256;
/// Maximum directory nesting depth when recursively importing dropped folders.
pub const MAX_IMPORT_DEPTH: usize = 16;
/// Maximum size in bytes for a single imported file (100 MiB).
pub const MAX_IMPORT_FILE_BYTES: u64 = 100 * 1024 * 1024;
/// Maximum aggregate bytes copied in a single import request (256 MiB).
pub const MAX_IMPORT_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// Request to copy external local files or folders into a vault directory via `weftleafd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportFilesRequest {
    pub vault_id: VaultId,
    /// Destination folder relative to the vault root (`""` for the vault root).
    pub target_relative_dir: String,
    /// Absolute local filesystem paths from an OS drag-and-drop payload.
    pub source_paths: Vec<String>,
}

/// Metadata for a single file successfully copied into the vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedFileEntry {
    pub relative_path: String,
    pub byte_len: u64,
    pub renamed: bool,
    pub is_markdown: bool,
}

/// An external item skipped during import along with a user-facing reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedImportEntry {
    pub source_name: String,
    pub reason: String,
}

/// Outcome of a daemon-side drag-and-drop import operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportFilesResponse {
    pub vault_id: VaultId,
    pub target_relative_dir: String,
    pub imported: Vec<ImportedFileEntry>,
    pub created_dirs: Vec<String>,
    pub skipped: Vec<SkippedImportEntry>,
}

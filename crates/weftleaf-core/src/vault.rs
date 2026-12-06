use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, ErrorCode};
use crate::model::VaultId;

/// Hidden metadata folder created at the root of every registered Weftleaf vault.
pub const VAULT_MARKER_DIR: &str = ".weftleaf";
/// JSON manifest file inside [`VAULT_MARKER_DIR`] marking a folder as a Weftleaf vault.
pub const VAULT_MANIFEST_FILE: &str = "vault.json";
/// Current schema version for `<vault>/.weftleaf/vault.json`.
pub const VAULT_MANIFEST_SCHEMA_VERSION: u32 = 2;

/// Dual-domain vault classification (ADR-010).
/// - `Notes`: personal notes vault, strictly isolated from AI clients by default.
/// - `Memory`: AI-collaborative memory vault (Global or Project scoped).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultKind {
    #[default]
    Notes,
    Memory,
}

impl VaultKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Notes => "notes",
            Self::Memory => "memory",
        }
    }
}

impl fmt::Display for VaultKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for VaultKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "notes" => Ok(Self::Notes),
            "memory" => Ok(Self::Memory),
            other => Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!("unknown vault kind `{other}`"),
            )),
        }
    }
}

/// Scope of a [`VaultKind::Memory`] vault (ADR-010).
/// - `Global`: universal personal rules & cross-project experience (strictly read-only to AI).
/// - `Project`: project-specific decisions & pitfalls (controlled autonomous AI write when opted in).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    Global,
    Project,
}

impl MemoryScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Global => "全局记忆",
            Self::Project => "项目记忆",
        }
    }
}

impl fmt::Display for MemoryScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MemoryScope {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "global" => Ok(Self::Global),
            "project" => Ok(Self::Project),
            other => Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!("unknown memory scope `{other}`"),
            )),
        }
    }
}

/// Lifecycle status of a registered vault in `state.sqlite`.
/// Memory vaults deactivate logically on removal to preserve audit and recovery history (ADR-010).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultStatus {
    #[default]
    Active,
    Inactive,
}

impl VaultStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Inactive => "inactive",
        }
    }
}

impl FromStr for VaultStatus {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "active" => Ok(Self::Active),
            "inactive" => Ok(Self::Inactive),
            other => Err(CoreError::new(
                ErrorCode::Internal,
                format!("unknown vault status `{other}`"),
            )),
        }
    }
}

/// Validates that `kind` and `memory_scope` form a legal pair.
pub fn validate_vault_kind_and_scope(
    kind: VaultKind,
    memory_scope: Option<MemoryScope>,
) -> Result<(), CoreError> {
    match (kind, memory_scope) {
        (VaultKind::Notes, None) => Ok(()),
        (VaultKind::Notes, Some(_)) => Err(CoreError::new(
            ErrorCode::InvalidPath,
            "notes vault cannot specify a memory_scope",
        )),
        (VaultKind::Memory, Some(_)) => Ok(()),
        (VaultKind::Memory, None) => Err(CoreError::new(
            ErrorCode::InvalidPath,
            "memory vault must specify memory_scope (`global` or `project`)",
        )),
    }
}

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
    #[serde(default)]
    pub kind: VaultKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_scope: Option<MemoryScope>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Request to create a new local vault subfolder inside an existing parent directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateVaultRequest {
    pub parent_dir: String,
    pub name: String,
    #[serde(default)]
    pub kind: VaultKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_scope: Option<MemoryScope>,
}

/// Request to ensure (reuse or auto-create) a managed AI memory vault under the unified
/// memory storage root (`UserConfig::memory_root_dir` or `<profile_dir>/memories`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnsureManagedMemoryVaultRequest {
    pub scope: MemoryScope,
    /// Project display name used for naming the managed folder when `scope == MemoryScope::Project`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSummary {
    pub vault_id: VaultId,
    pub root_path: String,
    pub display_name: String,
    pub available: bool,
    #[serde(default)]
    pub has_marker: bool,
    #[serde(default)]
    pub kind: VaultKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_scope: Option<MemoryScope>,
    #[serde(default)]
    pub status: VaultStatus,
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
    /// Optional preferred display title (for Memory vaults, populated from the first `# H1` heading).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_title: Option<String>,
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

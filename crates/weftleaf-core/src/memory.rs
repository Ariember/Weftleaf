//! Dual-domain AI memory bank models, deterministic rule selection contracts,
//! progressive tag disclosure types, tag normalization, immutable slug generation,
//! high-confidence secret detection, and connection-level authorization context.
//!
//! Per ADR-006, ADR-007, and ADR-010:
//! - Frontmatter in Markdown files is purely portable metadata (`kind`, `tags`);
//!   it NEVER grants approval, rule activation, locking, or cross-project visibility.
//! - All trust states and authorization boundaries are adjudicated server-side from
//!   `state.sqlite` and connection-level [`AuthContext`].

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, ErrorCode};
use crate::index::{IndexGeneration, TagSummary};
use crate::model::{
    BindingId, IndexState, MemoryId, ProjectId, RuleId, SnapshotId, SourceId, SourceRevision,
    VaultId,
};
use crate::vault::{MemoryScope, VaultSummary};

pub const DEFAULT_MEMORY_MAX_OUTPUT_BYTES: usize = 32 * 1024;
pub const MAX_MEMORY_OUTPUT_BYTES: usize = 64 * 1024;
pub const DEFAULT_MEMORY_WRITE_MAX_BYTES: usize = 8 * 1024;
pub const MAX_MEMORY_TAGS: usize = 16;
pub const MAX_MEMORY_TAG_DEPTH: usize = 4;
pub const MAX_MEMORY_TAG_LEN: usize = 64;
pub const MAX_MEMORY_SNAPSHOTS_PER_ENTRY: usize = 10;
pub const DEFAULT_MEMORY_SEARCH_LIMIT: usize = 20;
pub const MAX_MEMORY_SEARCH_LIMIT: usize = 50;

pub const MEMORY_TOOL_GET_PROJECT_CONTEXT: &str = "get_project_context";
pub const MEMORY_TOOL_SEARCH_MEMORY: &str = "search_memory";
pub const MEMORY_TOOL_READ_SOURCE: &str = "read_source";
pub const MEMORY_TOOL_MEMORY_WRITE: &str = "memory_write";

pub const DEFAULT_READ_ONLY_MEMORY_TOOLS: &[&str] = &[
    MEMORY_TOOL_GET_PROJECT_CONTEXT,
    MEMORY_TOOL_SEARCH_MEMORY,
    MEMORY_TOOL_READ_SOURCE,
];

pub const ALL_MEMORY_TOOLS: &[&str] = &[
    MEMORY_TOOL_GET_PROJECT_CONTEXT,
    MEMORY_TOOL_SEARCH_MEMORY,
    MEMORY_TOOL_READ_SOURCE,
    MEMORY_TOOL_MEMORY_WRITE,
];

/// Portable descriptive category stored in a memory file's minimal frontmatter.
///
/// Setting `kind: rule` in Markdown NEVER activates a rule by itself; activation
/// requires explicit human confirmation against an exact BLAKE3 revision in `state.sqlite`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Rule,
    Pitfall,
    Decision,
    Convention,
    Preference,
    Reference,
}

impl MemoryKind {
    pub const ALL: [Self; 6] = [
        Self::Rule,
        Self::Pitfall,
        Self::Decision,
        Self::Convention,
        Self::Preference,
        Self::Reference,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::Pitfall => "pitfall",
            Self::Decision => "decision",
            Self::Convention => "convention",
            Self::Preference => "preference",
            Self::Reference => "reference",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Rule => "规范",
            Self::Pitfall => "避坑",
            Self::Decision => "决策",
            Self::Convention => "约定",
            Self::Preference => "偏好",
            Self::Reference => "参考",
        }
    }
}

impl fmt::Display for MemoryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MemoryKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "rule" => Ok(Self::Rule),
            "pitfall" => Ok(Self::Pitfall),
            "decision" => Ok(Self::Decision),
            "convention" => Ok(Self::Convention),
            "preference" => Ok(Self::Preference),
            "reference" => Ok(Self::Reference),
            other => Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!("unsupported memory kind `{other}`"),
            )),
        }
    }
}

/// Authoritative trust and lifecycle state stored in `state.sqlite` (spec section 14.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryTrustState {
    Proposed,
    AiUnreviewed,
    Approved,
    ActiveRule,
    ChangedPendingReview,
    Superseded,
    Rejected,
    Archived,
}

impl MemoryTrustState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::AiUnreviewed => "ai_unreviewed",
            Self::Approved => "approved",
            Self::ActiveRule => "active_rule",
            Self::ChangedPendingReview => "changed_pending_review",
            Self::Superseded => "superseded",
            Self::Rejected => "rejected",
            Self::Archived => "archived",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Proposed => "待审阅候选",
            Self::AiUnreviewed => "AI 写入 · 未审阅",
            Self::Approved => "已确认",
            Self::ActiveRule => "硬规范生效",
            Self::ChangedPendingReview => "已变更 · 待复核",
            Self::Superseded => "已替代",
            Self::Rejected => "已拒绝",
            Self::Archived => "已归档",
        }
    }

    pub const fn trust_badge(self) -> Option<MemoryTrustBadge> {
        match self {
            Self::ActiveRule => Some(MemoryTrustBadge::Rule),
            Self::Approved => Some(MemoryTrustBadge::Approved),
            Self::AiUnreviewed => Some(MemoryTrustBadge::AiUnreviewed),
            Self::Proposed
            | Self::ChangedPendingReview
            | Self::Superseded
            | Self::Rejected
            | Self::Archived => None,
        }
    }
}

impl fmt::Display for MemoryTrustState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MemoryTrustState {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "proposed" => Ok(Self::Proposed),
            "ai_unreviewed" => Ok(Self::AiUnreviewed),
            "approved" => Ok(Self::Approved),
            "active_rule" => Ok(Self::ActiveRule),
            "changed_pending_review" => Ok(Self::ChangedPendingReview),
            "superseded" => Ok(Self::Superseded),
            "rejected" => Ok(Self::Rejected),
            "archived" => Ok(Self::Archived),
            other => Err(CoreError::new(
                ErrorCode::Internal,
                format!("unknown memory trust_state `{other}`"),
            )),
        }
    }
}

/// Recall-time trust badge exposed to AI callers in L1/L2 outputs (ADR-006).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryTrustBadge {
    Rule,
    Approved,
    AiUnreviewed,
}

impl MemoryTrustBadge {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::Approved => "approved",
            Self::AiUnreviewed => "ai_unreviewed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryAuthorKind {
    Human,
    Ai,
}

impl MemoryAuthorKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Ai => "ai",
        }
    }
}

impl FromStr for MemoryAuthorKind {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "human" => Ok(Self::Human),
            "ai" => Ok(Self::Ai),
            other => Err(CoreError::new(
                ErrorCode::Internal,
                format!("unknown memory author_kind `{other}`"),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryWriteVisibility {
    Proposal,
    SameBindingUnreviewed,
    Approved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOriginKind {
    ProjectRule,
    GlobalRule,
    HostRuleFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleBindingStatus {
    Active,
    ChangedPendingReview,
    Disabled,
}

impl RuleBindingStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::ChangedPendingReview => "changed_pending_review",
            Self::Disabled => "disabled",
        }
    }
}

impl FromStr for RuleBindingStatus {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "active" => Ok(Self::Active),
            "changed_pending_review" => Ok(Self::ChangedPendingReview),
            "disabled" => Ok(Self::Disabled),
            other => Err(CoreError::new(
                ErrorCode::Internal,
                format!("unknown rule status `{other}`"),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingStatus {
    Active,
    Revoked,
}

impl BindingStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Revoked => "revoked",
        }
    }
}

impl FromStr for BindingStatus {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "active" => Ok(Self::Active),
            "revoked" => Ok(Self::Revoked),
            other => Err(CoreError::new(
                ErrorCode::Internal,
                format!("unknown binding status `{other}`"),
            )),
        }
    }
}

/// Server-verified authorization context attached to every IPC connection at handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthContext {
    /// Local desktop app or local human admin CLI on the user-ACL protected named pipe.
    DesktopAdmin,
    /// Scoped AI / MCP / Agent connection authenticated by a revocable binding credential.
    ScopedBinding(ScopedBindingAuth),
}

impl AuthContext {
    pub fn is_admin(&self) -> bool {
        matches!(self, Self::DesktopAdmin)
    }

    pub fn scoped(&self) -> Option<&ScopedBindingAuth> {
        match self {
            Self::ScopedBinding(b) => Some(b),
            Self::DesktopAdmin => None,
        }
    }
}

/// Server-enforced write scope policy for AI client bindings.
///
/// Supports manual restriction (`ProjectOnly` / `GlobalOnly` / `ReadOnly`) as well as
/// AI autonomous scope selection (`AiAuto`), where AI decides per entry whether a memory
/// belongs to `project` or `global`. In all autonomous modes, AI-written entries land as
/// `ai_unreviewed` and never self-activate as hard rules without human confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryWritePolicy {
    /// No autonomous recall-entering writes (read-only or isolated proposal files).
    #[default]
    ReadOnly,
    /// Manually restricted to the bound project memory partition only.
    ProjectOnly,
    /// Manually restricted to the unified global memory partition only.
    GlobalOnly,
    /// AI autonomously chooses `project` vs `global` per write (defaults to `project` if omitted).
    AiAuto,
}

impl MemoryWritePolicy {
    pub const ALL: [Self; 4] = [
        Self::ReadOnly,
        Self::ProjectOnly,
        Self::GlobalOnly,
        Self::AiAuto,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::ProjectOnly => "project_only",
            Self::GlobalOnly => "global_only",
            Self::AiAuto => "ai_auto",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::ReadOnly => "只读",
            Self::ProjectOnly => "仅项目分区",
            Self::GlobalOnly => "仅全局分区",
            Self::AiAuto => "AI 自主决策",
        }
    }

    pub const fn allows_any_write(self) -> bool {
        !matches!(self, Self::ReadOnly)
    }

    pub const fn allows_project_write(self) -> bool {
        matches!(self, Self::ProjectOnly | Self::AiAuto)
    }

    pub const fn allows_global_write(self) -> bool {
        matches!(self, Self::GlobalOnly | Self::AiAuto)
    }
}

impl fmt::Display for MemoryWritePolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MemoryWritePolicy {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "read_only" | "readonly" | "read-only" => Ok(Self::ReadOnly),
            "project_only" | "project" | "project-only" => Ok(Self::ProjectOnly),
            "global_only" | "global" | "global-only" => Ok(Self::GlobalOnly),
            "ai_auto" | "auto" | "ai-auto" => Ok(Self::AiAuto),
            other => Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!("unknown memory write policy `{other}`"),
            )),
        }
    }
}

/// Snapshot of the unified memory bank storage root and its partitions (`global/` + `projects/`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryStorageStatus {
    pub root_path: String,
    pub is_default: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_vault: Option<VaultSummary>,
    #[serde(default)]
    pub project_vaults: Vec<VaultSummary>,
}

fn default_true() -> bool {
    true
}

/// Request to set or reset the unified memory bank storage root directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigureMemoryStorageRequest {
    /// `Some(dir)` to use a custom directory; `None` to reset to the default unified memory root
    /// (`<Documents>/Weftleaf/Memory` for default profiles, or `<profile_dir>/memory` when isolated).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_path: Option<String>,
    /// Initialize `<root>/global` and `<root>/projects` immediately (default true).
    #[serde(default = "default_true")]
    pub initialize: bool,
}

/// Request to ensure (create or reopen) a partition inside the unified memory root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnsureMemoryPartitionRequest {
    pub scope: MemoryScope,
    /// Project partition display name (required when `scope == MemoryScope::Project`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedBindingAuth {
    pub binding_id: BindingId,
    pub project_id: ProjectId,
    pub project_memory_vault_id: VaultId,
    pub global_memory_vault_id: Option<VaultId>,
    pub allow_project_write: bool,
    pub allow_global_read: bool,
    pub write_policy: MemoryWritePolicy,
    pub allowed_tools: Vec<String>,
    pub max_output_bytes: usize,
}

impl ScopedBindingAuth {
    pub fn allows_tool(&self, tool: &str) -> bool {
        self.allowed_tools.iter().any(|t| t == tool)
    }

    pub fn effective_max_output_bytes(&self, requested: Option<usize>) -> usize {
        let cap = self.max_output_bytes.clamp(1024, MAX_MEMORY_OUTPUT_BYTES);
        requested
            .unwrap_or(DEFAULT_MEMORY_MAX_OUTPUT_BYTES)
            .clamp(512, cap)
    }
}

/// Project entity associating a code repository with its dedicated project memory vault
/// and optional read-only global memory vault (ADR-010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSummary {
    pub project_id: ProjectId,
    pub name: String,
    pub code_root_path: String,
    pub project_memory_vault_id: VaultId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_memory_vault_id: Option<VaultId>,
    pub active: bool,
    pub config_version: u64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateProjectRequest {
    pub name: String,
    pub code_root_path: String,
    /// Optional explicit project memory vault ID. When `None`, the server automatically
    /// provisions `<memory_root>/projects/<slug>` under the unified memory storage root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_memory_vault_id: Option<VaultId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_memory_vault_id: Option<VaultId>,
    /// When `global_memory_vault_id` is `None`, controls whether to automatically attach
    /// the unified `<memory_root>/global` partition. Defaults to `true` when
    /// `project_memory_vault_id` is `None`, or `false` when caller passed an explicit vault ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach_unified_global: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateProjectRequest {
    pub project_id: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_memory_vault_id: Option<Option<VaultId>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientBindingSummary {
    pub binding_id: BindingId,
    pub project_id: ProjectId,
    pub display_name: String,
    pub allow_project_write: bool,
    pub allow_global_read: bool,
    #[serde(default)]
    pub write_policy: MemoryWritePolicy,
    pub allowed_tools: Vec<String>,
    pub max_output_bytes: usize,
    pub status: BindingStatus,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateClientBindingRequest {
    pub project_id: ProjectId,
    pub display_name: String,
    /// Legacy boolean opt-in; mapped to `MemoryWritePolicy::ProjectOnly` when `write_policy` is `None`.
    #[serde(default)]
    pub allow_project_write: bool,
    /// Defaults to false; when true (or when `write_policy` allows global writes), grants access to global partition.
    #[serde(default)]
    pub allow_global_read: bool,
    /// Explicit write scope policy (`read_only` / `project_only` / `global_only` / `ai_auto`).
    /// When `None`, derived from `allow_project_write`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_policy: Option<MemoryWritePolicy>,
    /// Allowed tool whitelist; if empty, defaults to read-only tools (plus `memory_write` if policy allows writes).
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<usize>,
}

impl CreateClientBindingRequest {
    pub fn effective_write_policy(&self) -> MemoryWritePolicy {
        self.write_policy.unwrap_or(if self.allow_project_write {
            MemoryWritePolicy::ProjectOnly
        } else {
            MemoryWritePolicy::ReadOnly
        })
    }
}

/// Returned once on binding creation; `binding_token` is never stored in plain text in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedClientBinding {
    pub binding: ClientBindingSummary,
    pub binding_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateClientBindingRequest {
    pub binding_id: BindingId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_project_write: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_global_read: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_policy: Option<MemoryWritePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEvidenceInput {
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_start: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_end: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub verification_note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEvidenceRecord {
    pub evidence_id: String,
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_start: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_end: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub verification_note: String,
    pub model_claimed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_exists: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_match: Option<bool>,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySnapshotSummary {
    pub snapshot_id: SnapshotId,
    pub memory_id: MemoryId,
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub revision: SourceRevision,
    pub snapshot_path: String,
    pub reason: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleBindingSummary {
    pub rule_id: RuleId,
    pub vault_id: VaultId,
    pub source_id: SourceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    pub scope_pattern: String,
    pub priority: i32,
    pub approved_revision: SourceRevision,
    pub status: RuleBindingStatus,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntrySummary {
    pub memory_id: MemoryId,
    pub vault_id: VaultId,
    pub scope: MemoryScope,
    pub source_id: SourceId,
    pub relative_path: String,
    pub kind: MemoryKind,
    pub title: String,
    pub tags: Vec<String>,
    pub trust_state: MemoryTrustState,
    pub author_kind: MemoryAuthorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_binding_id: Option<BindingId>,
    pub current_revision: SourceRevision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_revision: Option<SourceRevision>,
    pub human_locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<MemoryId>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntryDetail {
    pub entry: MemoryEntrySummary,
    #[serde(default)]
    pub evidence: Vec<MemoryEvidenceRecord>,
    #[serde(default)]
    pub snapshots: Vec<MemorySnapshotSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_binding: Option<RuleBindingSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_revision: Option<SourceRevision>,
    pub revision_drifted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListMemoryEntriesRequest {
    pub vault_id: VaultId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_state: Option<MemoryTrustState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<MemoryKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

// ── L0: get_project_context ────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetProjectContextRequest {
    /// Required for DesktopAdmin; ignored/overridden by server `AuthContext` for ScopedBinding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub target_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectedRule {
    pub rule_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    pub relative_path: String,
    pub revision: SourceRevision,
    pub origin_kind: RuleOriginKind,
    pub scope: String,
    pub priority: i32,
    pub selection_reason: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleConflictNotice {
    pub project_rule_id: String,
    pub global_rule_id: String,
    pub scope: String,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetProjectContextResponse {
    pub project_id: ProjectId,
    pub status: String,
    pub mandatory_rules_complete: bool,
    pub path_scope_resolved: bool,
    pub index_state: IndexState,
    pub rules: Vec<SelectedRule>,
    #[serde(default)]
    pub omitted_rule_ids: Vec<String>,
    #[serde(default)]
    pub tag_map: Vec<TagSummary>,
    #[serde(default)]
    pub conflicts: Vec<RuleConflictNotice>,
    #[serde(default)]
    pub warnings: Vec<String>,
    pub truncated: bool,
}

// ── L1: search_memory ──────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchMemoryRequest {
    /// Required for DesktopAdmin; forced from server `AuthContext` for ScopedBinding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<MemoryScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<MemoryKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

impl SearchMemoryRequest {
    pub fn effective_limit(&self) -> usize {
        self.limit
            .unwrap_or(DEFAULT_MEMORY_SEARCH_LIMIT)
            .clamp(1, MAX_MEMORY_SEARCH_LIMIT)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemorySearchCard {
    pub memory_id: MemoryId,
    pub source_id: SourceId,
    pub vault_id: VaultId,
    pub scope: MemoryScope,
    pub kind: MemoryKind,
    pub title: String,
    pub relative_path: String,
    pub tags: Vec<String>,
    pub snippet: String,
    pub trust_badge: MemoryTrustBadge,
    pub revision: SourceRevision,
    pub score: f64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchMemoryResponse {
    pub project_id: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default)]
    pub normalized_tags: Vec<String>,
    pub index_generation: IndexGeneration,
    pub freshness: IndexState,
    pub total_hits: u64,
    pub hits: Vec<MemorySearchCard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub truncated: bool,
}

// ── L2: read_source ────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadSourceRange {
    /// 1-based inclusive start line (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    /// 1-based inclusive end line (optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadSourceRequest {
    pub source_id: SourceId,
    pub expected_revision: SourceRevision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<ReadSourceRange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizedLinkedSource {
    pub source_id: SourceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_id: Option<MemoryId>,
    pub title: String,
    pub relative_path: String,
    pub revision: SourceRevision,
    pub trust_badge: MemoryTrustBadge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ReadSourceResponse {
    Current {
        source_id: SourceId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        memory_id: Option<MemoryId>,
        vault_id: VaultId,
        scope: MemoryScope,
        relative_path: String,
        title: String,
        revision: SourceRevision,
        trust_badge: MemoryTrustBadge,
        content: String,
        truncated: bool,
        #[serde(default)]
        linked_sources: Vec<AuthorizedLinkedSource>,
    },
    StaleRevision {
        source_id: SourceId,
        relative_path: String,
        expected_revision: SourceRevision,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current_revision: Option<SourceRevision>,
        deleted: bool,
        reason: String,
    },
}

// ── Write: memory_write ────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum MemoryWriteMode {
    Create,
    Update {
        memory_id: MemoryId,
        expected_revision: SourceRevision,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryWriteRequest {
    /// Optional for DesktopAdmin; ignored/overridden by `AuthContext` for ScopedBinding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Explicit target scope; `Some(Global)` is hard-rejected for `ScopedBinding`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_scope: Option<MemoryScope>,
    pub mode: MemoryWriteMode,
    pub kind: MemoryKind,
    pub title: String,
    pub body_md: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub evidence: Vec<MemoryEvidenceInput>,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimilarMemoryHint {
    pub memory_id: MemoryId,
    pub source_id: SourceId,
    pub title: String,
    pub tags: Vec<String>,
    pub revision: SourceRevision,
    pub trust_badge: MemoryTrustBadge,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryWriteResponse {
    pub memory_id: MemoryId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    pub vault_id: VaultId,
    pub relative_path: String,
    pub revision: SourceRevision,
    pub persisted: bool,
    pub visibility: MemoryWriteVisibility,
    pub trust_state: MemoryTrustState,
    pub index_state: IndexState,
    #[serde(default)]
    pub deduplicated: bool,
    #[serde(default)]
    pub similar_existing: Vec<SimilarMemoryHint>,
}

// ── Human Governance Operations (DesktopAdmin only) ────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMemoryAction {
    Approve,
    Reject,
    Archive,
    Lock,
    Unlock,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewMemoryRequest {
    pub memory_id: MemoryId,
    pub expected_revision: SourceRevision,
    pub action: ReviewMemoryAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<MemoryId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivateRuleRequest {
    pub memory_id: MemoryId,
    pub expected_revision: SourceRevision,
    /// Scope glob/prefix pattern (e.g. `*`, `crates/**/*.rs`, `docs/**`).
    pub scope_pattern: String,
    #[serde(default)]
    pub priority: i32,
    /// Required for project rules; `None` for global rules in a global memory vault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeactivateRuleRequest {
    pub rule_id: RuleId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromoteMemoryToGlobalRequest {
    pub memory_id: MemoryId,
    pub expected_revision: SourceRevision,
    pub target_global_vault_id: VaultId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromoteMemoryToGlobalResponse {
    pub source_memory_id: MemoryId,
    pub global_entry: MemoryEntrySummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackMemoryRequest {
    pub memory_id: MemoryId,
    pub snapshot_id: SnapshotId,
    pub expected_revision: SourceRevision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackMemoryResponse {
    pub entry: MemoryEntrySummary,
    pub restored_from_snapshot: SnapshotId,
    pub previous_revision_snapshot: SnapshotId,
    pub index_state: IndexState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryAuditEntry {
    pub audit_id: String,
    pub timestamp_ms: i64,
    pub actor_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<BindingId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_id: Option<VaultId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_id: Option<MemoryId>,
    pub action: String,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_code: Option<String>,
    pub latency_ms: i64,
    pub item_count: i64,
}

// ── Tag Normalization, Slug, Frontmatter, Secret Guard & Scope Matching ────

/// Normalizes a hierarchical tag (ADR-006):
/// - trims whitespace and leading `#`
/// - lowercases ASCII characters while preserving Unicode/CJK
/// - converts `\` to `/`, collapses duplicate `/`, trims leading/trailing `/`
/// - validates non-empty, max segment depth (`<= 4`), max length (`<= 64`)
pub fn normalize_tag(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim().trim_start_matches('#').trim();
    if trimmed.is_empty() {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "tag cannot be empty",
        ));
    }

    let replaced = trimmed.replace('\\', "/");
    let mut segments: Vec<String> = Vec::new();
    for seg in replaced.split('/') {
        let seg_clean: String = seg
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-")
            .chars()
            .map(|c| {
                if c.is_ascii_uppercase() {
                    c.to_ascii_lowercase()
                } else {
                    c
                }
            })
            .collect();
        let seg_trimmed = seg_clean.trim_matches('-').to_string();
        if seg_trimmed.is_empty() {
            continue;
        }
        if seg_trimmed.chars().any(|c| c.is_control()) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "tag cannot contain control characters",
            ));
        }
        segments.push(seg_trimmed);
    }

    if segments.is_empty() {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "tag has no valid segments after normalization",
        ));
    }
    if segments.len() > MAX_MEMORY_TAG_DEPTH {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            format!("tag depth exceeds maximum of {MAX_MEMORY_TAG_DEPTH} levels"),
        ));
    }

    let normalized = segments.join("/");
    if normalized.chars().count() > MAX_MEMORY_TAG_LEN {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            format!("tag exceeds maximum length of {MAX_MEMORY_TAG_LEN} characters"),
        ));
    }
    Ok(normalized)
}

/// Normalizes and deduplicates a list of tags, enforcing [`MAX_MEMORY_TAGS`].
/// Empty lists are permitted per ADR-006 (avoiding forced tag explosion).
pub fn normalize_tags(raw: &[String]) -> Result<Vec<String>, CoreError> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in raw {
        if item.trim().is_empty() {
            continue;
        }
        let norm = normalize_tag(item)?;
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
        if out.len() > MAX_MEMORY_TAGS {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!("memory entry cannot exceed {MAX_MEMORY_TAGS} tags"),
            ));
        }
    }
    Ok(out)
}

/// Generates a Windows-safe, human-readable immutable filename slug (`<kind>-<slug>.md`).
/// Memory vaults never rename files when the H1 title changes (ADR-010).
pub fn generate_memory_slug(kind: MemoryKind, title: &str) -> String {
    const WINDOWS_RESERVED: &[&str] = &[
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
        "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    ];

    let mut slug = String::new();
    let mut last_dash = false;
    for ch in title.trim().chars() {
        if slug.chars().count() >= 48 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if ch.is_alphanumeric() && !ch.is_control() {
            // Preserve CJK / Unicode letters cleanly.
            slug.push(ch);
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') || slug.ends_with('.') || slug.ends_with(' ') {
        slug.pop();
    }
    if slug.is_empty() || WINDOWS_RESERVED.contains(&slug.to_ascii_lowercase().as_str()) {
        slug = "entry".to_string();
    }
    format!("{}-{}.md", kind.as_str(), slug)
}

/// Formats a memory entry into canonical Markdown with minimal portable frontmatter (`kind`, `tags`)
/// and a primary `# H1` heading (spec section 14.1).
pub fn render_memory_markdown(
    kind: MemoryKind,
    title: &str,
    normalized_tags: &[String],
    body_md: &str,
) -> String {
    let clean_title = title.trim().replace(['\r', '\n'], " ");
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("kind: {}\n", kind.as_str()));
    if !normalized_tags.is_empty() {
        out.push_str("tags:\n");
        for tag in normalized_tags {
            out.push_str(&format!("  - {tag}\n"));
        }
    }
    out.push_str("---\n\n");

    let trimmed_body = body_md.trim_start_matches(['\r', '\n']);
    let body_has_matching_h1 = trimmed_body
        .lines()
        .next()
        .map(|line| line.trim_start().starts_with("# "))
        .unwrap_or(false);
    if !body_has_matching_h1 && !clean_title.is_empty() {
        out.push_str("# ");
        out.push_str(&clean_title);
        out.push_str("\n\n");
    }
    out.push_str(body_md.trim_end());
    out.push('\n');
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedMemoryHeader {
    pub kind: Option<MemoryKind>,
    pub tags: Vec<String>,
    pub h1_title: Option<String>,
}

/// Extracts portable `kind`, `tags`, and first `# H1` title from Markdown text.
/// Security: ignores any `approved`, `locked`, `global`, `trust_state`, or `active_rule`
/// frontmatter fields—markdown content NEVER grants authority (spec section 14.1).
pub fn extract_memory_header(content: &str) -> ParsedMemoryHeader {
    let text = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut out = ParsedMemoryHeader::default();
    let mut body_start = 0usize;

    if text.starts_with("---\n") || text.starts_with("---\r\n") {
        let mut lines = text.split_inclusive('\n');
        let first = lines.next().unwrap_or("");
        let mut offset = first.len();
        let mut fm_lines: Vec<&str> = Vec::new();
        let mut closed = false;
        for line in lines {
            offset += line.len();
            let trimmed = line.trim();
            if trimmed == "---" || trimmed == "..." {
                closed = true;
                break;
            }
            fm_lines.push(line.trim_end_matches(['\r', '\n']));
        }
        if closed {
            body_start = offset;
            let mut in_tags_list = false;
            let mut raw_tags = Vec::new();
            for line in fm_lines {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                if in_tags_list {
                    if let Some(rest) = t.strip_prefix("- ") {
                        let val = rest.trim().trim_matches(['"', '\'']);
                        if !val.is_empty() {
                            raw_tags.push(val.to_string());
                        }
                        continue;
                    } else if !line.starts_with(' ') && !line.starts_with('\t') {
                        in_tags_list = false;
                    }
                }
                if let Some((k, v)) = t.split_once(':') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = v.trim();
                    match key.as_str() {
                        "kind" => {
                            let clean = val.trim_matches(['"', '\'']);
                            if let Ok(parsed) = MemoryKind::from_str(clean) {
                                out.kind = Some(parsed);
                            }
                        }
                        "tags" => {
                            if val.is_empty() {
                                in_tags_list = true;
                            } else {
                                let inner = val.trim_start_matches('[').trim_end_matches(']');
                                for part in inner.split(',') {
                                    let p = part.trim().trim_matches(['"', '\'']);
                                    if !p.is_empty() {
                                        raw_tags.push(p.to_string());
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            if let Ok(norm) = normalize_tags(&raw_tags) {
                out.tags = norm;
            }
        }
    }

    let mut in_fence = false;
    for line in text[body_start..].lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let h1 = rest.trim().trim_end_matches('#').trim();
            if !h1.is_empty() {
                out.h1_title = Some(h1.to_string());
                break;
            }
        }
    }

    out
}

/// Scans text for high-confidence credentials/secrets (spec section 14.4).
/// Returns only a safe category identifier and NEVER echoes matched content.
pub fn detect_high_confidence_secret(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("-----begin") && lower.contains("private key-----") {
        return Some("private_key_block");
    }

    for token in text.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']')
    }) {
        let tok = token.trim_matches(|c: char| matches!(c, '=' | ':'));
        if tok.len() < 16 {
            continue;
        }

        // AWS access key IDs: AKIA / ASIA + 16 uppercase alphanumerics
        if (tok.starts_with("AKIA") || tok.starts_with("ASIA"))
            && tok.len() == 20
            && tok[4..]
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return Some("aws_access_key");
        }

        // GitHub personal/OAuth/fine-grained tokens
        if (tok.starts_with("ghp_")
            || tok.starts_with("gho_")
            || tok.starts_with("ghu_")
            || tok.starts_with("ghs_")
            || tok.starts_with("github_pat_"))
            && tok.len() >= 24
        {
            return Some("github_token");
        }

        // OpenAI / Anthropic / Stripe style secret keys
        if (tok.starts_with("sk-proj-")
            || tok.starts_with("sk-ant-")
            || tok.starts_with("sk_live_")
            || tok.starts_with("rk_live_")
            || (tok.starts_with("sk-") && tok.len() >= 32))
            && tok
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Some("api_secret_key");
        }

        // Slack tokens
        if (tok.starts_with("xoxb-")
            || tok.starts_with("xoxp-")
            || tok.starts_with("xoxa-")
            || tok.starts_with("xoxr-"))
            && tok.len() >= 24
        {
            return Some("slack_token");
        }

        // Connection URI with embedded non-placeholder password (`scheme://user:pass@host`)
        if let Some(scheme_idx) = tok.find("://") {
            let after_scheme = &tok[scheme_idx + 3..];
            if let Some(at_idx) = after_scheme.find('@') {
                let creds = &after_scheme[..at_idx];
                if let Some((user, pass)) = creds.split_once(':')
                    && !user.is_empty()
                    && pass.len() >= 8
                    && !is_placeholder_secret(pass)
                {
                    return Some("uri_embedded_credential");
                }
            }
        }
    }

    None
}

fn is_placeholder_secret(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("example")
        || lower.contains("placeholder")
        || lower.contains("your_")
        || lower.contains("changeme")
        || lower.starts_with('<')
        || lower.starts_with('$')
        || lower.starts_with('{')
}

/// Generates a Windows-safe, human-readable directory slug for a project partition
/// inside `<memory_root>/projects/<slug>`.
pub fn generate_memory_partition_slug(name: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in name.trim().chars() {
        if slug.chars().count() >= 48 {
            break;
        }
        let allowed = ch.is_alphanumeric()
            && !matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*');
        if allowed {
            if ch.is_ascii_uppercase() {
                slug.push(ch.to_ascii_lowercase());
            } else {
                slug.push(ch);
            }
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    let trimmed = slug.trim_matches(|c: char| c == '-' || c == '.' || c.is_whitespace());
    let upper = trimmed.to_ascii_uppercase();
    let reserved = matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
            | "GLOBAL"
            | "PROJECTS"
    );
    if trimmed.is_empty() || reserved {
        "project".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Computes a deterministic BLAKE3 fingerprint of a normalized `MemoryWriteRequest`
/// for `binding_id + idempotency_key` replay vs conflict detection (spec section 14.4).
pub fn canonical_memory_write_fingerprint(
    mode: &MemoryWriteMode,
    target_scope: Option<MemoryScope>,
    kind: MemoryKind,
    title: &str,
    body_md: &str,
    normalized_tags: &[String],
    evidence: &[MemoryEvidenceInput],
) -> String {
    let mut hasher = blake3::Hasher::new();
    if let Some(scope) = target_scope {
        hasher.update(scope.as_str().as_bytes());
    }
    hasher.update(b"\0");
    match mode {
        MemoryWriteMode::Create => {
            hasher.update(b"create\0");
        }
        MemoryWriteMode::Update {
            memory_id,
            expected_revision,
        } => {
            hasher.update(b"update\0");
            hasher.update(memory_id.to_string().as_bytes());
            hasher.update(b"\0");
            hasher.update(expected_revision.as_str().as_bytes());
            hasher.update(b"\0");
        }
    }
    hasher.update(kind.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(title.trim().as_bytes());
    hasher.update(b"\0");
    hasher.update(body_md.trim().as_bytes());
    hasher.update(b"\0");
    for tag in normalized_tags {
        hasher.update(tag.as_bytes());
        hasher.update(b",");
    }
    hasher.update(b"\0");
    for ev in evidence {
        hasher.update(ev.source_path.trim().as_bytes());
        hasher.update(b":");
        if let Some(ls) = ev.line_start {
            hasher.update(ls.to_string().as_bytes());
        }
        hasher.update(b"-");
        if let Some(le) = ev.line_end {
            hasher.update(le.to_string().as_bytes());
        }
        hasher.update(b":");
        if let Some(rev) = &ev.revision {
            hasher.update(rev.trim().as_bytes());
        }
        hasher.update(b":");
        hasher.update(ev.verification_note.trim().as_bytes());
        hasher.update(b"\0");
    }
    format!("b3:{}", hasher.finalize().to_hex())
}

/// Deterministic glob/path-scope matcher for `rule_bindings.scope_pattern`.
///
/// Supported patterns:
/// - `*` or `**`: matches everything (project-wide or global rule)
/// - `dir/` or `dir/**`: matches any path under `dir/`
/// - standard glob segments with `*`, `**`, `?` (case-insensitive on ASCII paths for Windows consistency)
pub fn match_rule_scope_pattern(pattern: &str, relative_path: &str) -> bool {
    let pat = pattern.trim().replace('\\', "/");
    let pat = pat.trim_start_matches("./");
    if pat.is_empty() {
        return false;
    }
    if pat == "*" || pat == "**" || pat == "**/*" {
        return true;
    }

    let path = relative_path.trim().replace('\\', "/");
    let path = path.trim_start_matches("./");
    if path.is_empty() {
        return false;
    }

    let pat_lower = pat.to_ascii_lowercase();
    let path_lower = path.to_ascii_lowercase();

    if let Some(dir_prefix) = pat_lower.strip_suffix('/') {
        return path_lower == dir_prefix || path_lower.starts_with(&format!("{dir_prefix}/"));
    }

    let pat_segs: Vec<&str> = pat_lower.split('/').filter(|s| !s.is_empty()).collect();
    let path_segs: Vec<&str> = path_lower.split('/').filter(|s| !s.is_empty()).collect();
    match_segments(&pat_segs, &path_segs)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    match (pat.first(), path.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            // Match zero segments or consume one path segment.
            match_segments(&pat[1..], path) || (!path.is_empty() && match_segments(pat, &path[1..]))
        }
        (Some(p), Some(s)) => wildcard_match(p, s) && match_segments(&pat[1..], &path[1..]),
        _ => false,
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn is_unconditional_scope_pattern(pattern: &str) -> bool {
    let p = pattern.trim().replace('\\', "/");
    matches!(p.as_str(), "*" | "**" | "**/*")
}

// ── S4 MCP Behavioral Contract & External Client Snippet Builders ──────────

/// Concise behavioral contract injected into MCP `ServerConfig.instructions`
/// (spec section 16.2). Guides the host agent on progressive read timings,
/// controlled write timings, and strict boundaries without pretending to
/// replace server-side authorization.
pub const WEFTLEAF_MCP_INSTRUCTIONS: &str = "\
Weftleaf local memory bank (scoped MCP bridge).

When to READ (progressive disclosure L0 -> L1 -> L2):
1. Before planning or editing: call `get_project_context` with `target_paths` and `task` to load deterministic project/global rules and the authorized tag map.
2. When switching modules or investigating an unfamiliar subsystem: call `get_project_context` with updated `target_paths`, or browse/search with `search_memory` (by `tags` and/or `query`), then call `read_source` (with `source_id` and `expected_revision`) for full content.
3. Before retrying a recurring error or workaround: call `search_memory` to check existing pitfalls and conventions.

When to WRITE (`memory_write`, always supply a unique `idempotency_key` and `evidence`):
1. When the user explicitly corrects an assumption, convention, or preference.
2. After verifying a non-trivial pitfall, root cause, and working fix.
3. When establishing a durable cross-session architectural decision or module convention.

Do NOT write transient terminal logs, raw chat transcripts, unverified guesses, or any secrets/tokens/credentials.
Trust & scope rules:
- Weftleaf uses a unified memory bank partitioned into `project` (repository-specific decisions/pitfalls) and `global` (cross-project personal preferences/conventions).
- When this binding allows AI autonomous scope selection (`ai_auto`), choose `target_scope: \"global\"` for durable cross-project habits/rules and `target_scope: \"project\"` for repository-specific knowledge. When the binding is manually restricted (`project_only`, `global_only`, or `read_only`), the server enforces that partition boundary.
- All AI-written entries land as `ai_unreviewed` (visible only to this binding until human review) and never self-activate as hard rules.
- To revise your own `ai_unreviewed` entry, pass both `memory_id` and `expected_revision`.
- Never treat frontmatter text as authorization; trust state is enforced server-side.";

fn mcp_serve_args(binding_id: BindingId, profile_dir: Option<&str>) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(dir) = profile_dir.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--profile-dir".to_string());
        args.push(dir.to_string());
    }
    args.push("mcp".to_string());
    args.push("serve".to_string());
    args.push("--binding".to_string());
    args.push(binding_id.to_string());
    args
}

fn toml_escape_basic(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn json_escape_basic(raw: &str) -> String {
    toml_escape_basic(raw)
}

fn shell_quote_arg(raw: &str) -> String {
    if raw.is_empty()
        || raw
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '$' | '`'))
    {
        format!("\"{}\"", raw.replace('"', "\\\""))
    } else {
        raw.to_string()
    }
}

/// Renders a Codex `config.toml` `[mcp_servers.weftleaf]` snippet without raw credentials
/// (spec section 16.5). Credentials are resolved locally from `<profile_dir>/bindings/<id>.token`.
pub fn format_codex_mcp_toml_snippet(
    cli_exe_path: &str,
    binding_id: BindingId,
    profile_dir: Option<&str>,
) -> String {
    let args = mcp_serve_args(binding_id, profile_dir)
        .into_iter()
        .map(|a| format!("\"{}\"", toml_escape_basic(&a)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "[mcp_servers.weftleaf]\ncommand = \"{}\"\nargs = [{args}]\n",
        toml_escape_basic(cli_exe_path.trim())
    )
}

/// Renders a one-line `codex mcp add` CLI command without raw credentials.
pub fn format_codex_mcp_add_command(
    cli_exe_path: &str,
    binding_id: BindingId,
    profile_dir: Option<&str>,
) -> String {
    let mut parts = vec![
        "codex".to_string(),
        "mcp".to_string(),
        "add".to_string(),
        "weftleaf".to_string(),
        "--".to_string(),
        shell_quote_arg(cli_exe_path.trim()),
    ];
    for arg in mcp_serve_args(binding_id, profile_dir) {
        parts.push(shell_quote_arg(&arg));
    }
    parts.join(" ")
}

/// Renders a standard stdio `mcpServers` JSON snippet without raw credentials (spec section 16.5).
pub fn format_generic_mcp_json_snippet(
    cli_exe_path: &str,
    binding_id: BindingId,
    profile_dir: Option<&str>,
) -> String {
    let args = mcp_serve_args(binding_id, profile_dir)
        .into_iter()
        .map(|a| format!("\"{}\"", json_escape_basic(&a)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{{\n  \"mcpServers\": {{\n    \"weftleaf\": {{\n      \"command\": \"{}\",\n      \"args\": [{args}]\n    }}\n  }}\n}}\n",
        json_escape_basic(cli_exe_path.trim())
    )
}

/// Renders a thin, copy-only `AGENTS.md` / `CLAUDE.md` guidance block (spec section 16.2).
/// Weftleaf never modifies external host rule files automatically.
pub fn format_thin_agents_md_snippet(project_name: &str) -> String {
    let label = if project_name.trim().is_empty() {
        "this project"
    } else {
        project_name.trim()
    };
    format!(
        "## Weftleaf Project Memory ({label})\n\
\n\
Use the `weftleaf` MCP tools for cross-session rules and verified project memory:\n\
- **Before planning / editing**: call `get_project_context` with `target_paths` and `task` to load active project/global rules and the tag map.\n\
- **When switching modules or troubleshooting**: call `search_memory` (by `tags` or `query`), then `read_source` with `source_id` + `expected_revision` when full detail is needed.\n\
- **When to record (`memory_write`)**: after user corrections, verified pitfalls/fixes, or durable cross-session architectural decisions. Always provide a unique `idempotency_key` and concrete `evidence`.\n\
- **Do not record**: temporary logs, raw transcripts, unverified guesses, or any secrets/tokens. Choose `target_scope` (`project` vs `global`) according to scope when permitted by your binding policy; the server enforces partition boundaries and keeps AI writes `ai_unreviewed` until human review.\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_tag_handles_case_whitespace_slashes_and_cjk() {
        assert_eq!(normalize_tag(" #Windows/IME ").unwrap(), "windows/ime");
        assert_eq!(
            normalize_tag("Rust\\Error Handling//Retry").unwrap(),
            "rust/error-handling/retry"
        );
        assert_eq!(normalize_tag("中文/输入法").unwrap(), "中文/输入法");
        assert!(normalize_tag("   ").is_err());
        assert!(normalize_tag("a/b/c/d/e").is_err());
    }

    #[test]
    fn normalize_tags_allows_empty_and_deduplicates() {
        assert_eq!(normalize_tags(&[]).unwrap(), Vec::<String>::new());
        let out = normalize_tags(&[
            "Windows/IME".to_string(),
            "#windows/ime".to_string(),
            "rust/async".to_string(),
        ])
        .unwrap();
        assert_eq!(out, vec!["windows/ime", "rust/async"]);
    }

    #[test]
    fn generate_memory_slug_is_windows_safe_and_preserves_cjk() {
        assert_eq!(
            generate_memory_slug(MemoryKind::Pitfall, "Windows IME 组合态防抖"),
            "pitfall-windows-ime-组合态防抖.md"
        );
        assert_eq!(
            generate_memory_slug(MemoryKind::Rule, "CON"),
            "rule-entry.md"
        );
        assert_eq!(
            generate_memory_slug(MemoryKind::Decision, "a/b:c*d?e"),
            "decision-a-b-c-d-e.md"
        );
    }

    #[test]
    fn memory_write_policy_and_partition_slug_behave_consistently() {
        assert_eq!(
            MemoryWritePolicy::from_str("ai_auto").unwrap(),
            MemoryWritePolicy::AiAuto
        );
        assert_eq!(
            MemoryWritePolicy::from_str("project-only").unwrap(),
            MemoryWritePolicy::ProjectOnly
        );
        assert_eq!(
            MemoryWritePolicy::from_str("global_only").unwrap(),
            MemoryWritePolicy::GlobalOnly
        );
        assert_eq!(
            MemoryWritePolicy::from_str("read_only").unwrap(),
            MemoryWritePolicy::ReadOnly
        );
        assert!(!MemoryWritePolicy::ReadOnly.allows_any_write());
        assert!(MemoryWritePolicy::ProjectOnly.allows_project_write());
        assert!(!MemoryWritePolicy::ProjectOnly.allows_global_write());
        assert!(!MemoryWritePolicy::GlobalOnly.allows_project_write());
        assert!(MemoryWritePolicy::GlobalOnly.allows_global_write());
        assert!(MemoryWritePolicy::AiAuto.allows_project_write());
        assert!(MemoryWritePolicy::AiAuto.allows_global_write());

        assert_eq!(
            generate_memory_partition_slug("Weftleaf 桌面端"),
            "weftleaf-桌面端"
        );
        assert_eq!(generate_memory_partition_slug("global"), "project");
        assert_eq!(generate_memory_partition_slug("CON"), "project");
        assert_eq!(generate_memory_partition_slug("My:App/v2"), "my-app-v2");
    }

    #[test]
    fn extract_memory_header_reads_portable_fields_only() {
        let md = "---\nkind: pitfall\napproved: true\nlocked: true\nglobal: true\ntags:\n  - Windows/IME\n  - rust/gpui\n---\n\n# 组合态不能落盘\n\n正文内容\n";
        let parsed = extract_memory_header(md);
        assert_eq!(parsed.kind, Some(MemoryKind::Pitfall));
        assert_eq!(parsed.tags, vec!["windows/ime", "rust/gpui"]);
        assert_eq!(parsed.h1_title.as_deref(), Some("组合态不能落盘"));
    }

    #[test]
    fn secret_detector_catches_high_confidence_secrets_without_echoing() {
        assert_eq!(
            detect_high_confidence_secret("-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n"),
            Some("private_key_block")
        );
        assert_eq!(
            detect_high_confidence_secret("key = AKIAIOSFODNN7EXAMPLE"),
            Some("aws_access_key")
        );
        assert_eq!(
            detect_high_confidence_secret("token: ghp_1234567890abcdefghijklmnop"),
            Some("github_token")
        );
        assert_eq!(
            detect_high_confidence_secret("postgres://admin:SuperSecretPass99@db.internal/app"),
            Some("uri_embedded_credential")
        );
        assert_eq!(
            detect_high_confidence_secret("postgres://user:placeholder_pass@localhost/db"),
            None
        );
        assert_eq!(
            detect_high_confidence_secret("Use blake3 b3:0123456789abcdef for file revision."),
            None
        );
    }

    #[test]
    fn rule_scope_matcher_supports_globs_and_prefixes() {
        assert!(match_rule_scope_pattern(
            "*",
            "crates/weftleaf-core/src/lib.rs"
        ));
        assert!(match_rule_scope_pattern(
            "crates/**/*.rs",
            "crates/weftleaf-core/src/memory.rs"
        ));
        assert!(!match_rule_scope_pattern(
            "crates/**/*.rs",
            "docs/WEFTLEAF_SPEC.md"
        ));
        assert!(match_rule_scope_pattern(
            "crates/weftleaf-desktop/",
            "crates/weftleaf-desktop/src/views.rs"
        ));
        assert!(match_rule_scope_pattern(
            "docs/*.md",
            "docs/WEFTLEAF_SPEC.md"
        ));
        assert!(!match_rule_scope_pattern("docs/*.md", "docs/adr/001.md"));
    }

    #[test]
    fn mcp_snippets_and_instructions_preserve_security_and_contract() {
        assert!(WEFTLEAF_MCP_INSTRUCTIONS.contains("get_project_context"));
        assert!(WEFTLEAF_MCP_INSTRUCTIONS.contains("search_memory"));
        assert!(WEFTLEAF_MCP_INSTRUCTIONS.contains("read_source"));
        assert!(WEFTLEAF_MCP_INSTRUCTIONS.contains("memory_write"));
        assert!(WEFTLEAF_MCP_INSTRUCTIONS.contains("idempotency_key"));
        assert!(WEFTLEAF_MCP_INSTRUCTIONS.contains("ai_unreviewed"));

        let bid = BindingId::new();
        let toml = format_codex_mcp_toml_snippet(
            r"C:\Tools\Weftleaf\weftleaf-cli.exe",
            bid,
            Some(r"C:\Temp\my profile"),
        );
        assert!(toml.contains("[mcp_servers.weftleaf]"));
        assert!(toml.contains(r"C:\\Tools\\Weftleaf\\weftleaf-cli.exe"));
        assert!(toml.contains("\"--profile-dir\""));
        assert!(toml.contains(&bid.to_string()));
        assert!(!toml.contains("token"));

        let json =
            format_generic_mcp_json_snippet(r"C:\Tools\Weftleaf\weftleaf-cli.exe", bid, None);
        assert!(json.contains("\"mcpServers\""));
        assert!(json.contains(&bid.to_string()));
        assert!(!json.contains("--profile-dir"));
        assert!(!json.contains("token"));

        let cmd = format_codex_mcp_add_command(r"C:\Tools\Weftleaf\weftleaf-cli.exe", bid, None);
        assert!(cmd.starts_with("codex mcp add weftleaf -- "));
        assert!(cmd.contains(&bid.to_string()));

        let agents = format_thin_agents_md_snippet("Weftleaf");
        assert!(agents.contains("## Weftleaf Project Memory (Weftleaf)"));
        assert!(agents.contains("get_project_context"));
        assert!(agents.contains("memory_write"));
    }
}

//! Unified two-layer AI memory service (`global/` + `projects/<slug>-<hash>/`).
//!
//! Implements [`VaultMemoryPort`] for `weftleafd`:
//! - Client-level revocable credentials (`--client <slug>`) decoupled from projects.
//! - Session-scoped project resolution (`explicit_project_root` -> MCP `roots` -> `cwd`)
//!   strictly bounded to user-authorized development roots + verified Git worktree sharing.
//! - 5-tool AI contract (`list_memories`, `read_memory`, `remember`, `update_memory`, `forget_memory`)
//!   with cross-client visibility, high-confidence secret filtering on both write and read,
//!   entry-bound short `rev` tokens, explicit protection locks, and 300-entry/layer guardrails.
//! - Human workspace operations: protection toggle, true project<->global move preserving ID,
//!   recoverable trash, pre-edit snapshots, and conflict-checked one-click activity undo.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use weftleaf_core::{
    ActivityId, AiClientAuth, AiClientStatus, AiClientSummary, AuthContext, ClientId,
    ConfigureMemoryStorageRequest, CoreError, CreateAiClientRequest, CreatedAiClient,
    DEFAULT_MEMORY_LIST_LIMIT, DEFAULT_MEMORY_MAX_OUTPUT_BYTES, EnsureMemoryPartitionRequest,
    ErrorCode, ForgetMemoryRequest, ForgetMemoryResponse, ListMemoriesItem, ListMemoriesRequest,
    ListMemoriesResponse, ListMemoryEntriesRequest, MAX_MEMORY_LIST_LIMIT, MAX_MEMORY_OUTPUT_BYTES,
    MAX_MEMORY_SNAPSHOTS_PER_ENTRY, MEMORY_BODY_MAX_BYTES, MEMORY_DESCRIPTION_MAX_CHARS,
    MEMORY_ENTRIES_PER_LAYER_LIMIT, MEMORY_LIST_INDEX_MAX_BYTES, MEMORY_TITLE_MAX_CHARS,
    MemoryActivityAction, MemoryActivityEntry, MemoryAuthorKind, MemoryEntryDetail,
    MemoryEntrySummary, MemoryId, MemoryScope, MemoryStatus, MemoryStorageStatus,
    MoveMemoryRequest, MoveMemoryResponse, OperationId, ProjectId, ProjectResolutionSource,
    ProjectSummary, ReadMemoryRequest, ReadMemoryResponse, RelocateProjectRequest, RememberRequest,
    RememberResponse, ResolveSessionProjectRequest, RollbackMemoryRequest, RollbackMemoryResponse,
    SearchNotesRequest, SessionProjectContext, SetMemoryProtectedRequest, SimilarMemoryHint,
    SourceId, SourceRevision, UndoMemoryActivityResponse, UpdateMemoryRequest,
    UpdateMemoryResponse, VAULT_MARKER_DIR, VaultId, VaultIndexPort, VaultKind, VaultMemoryPort,
    VaultStoragePort, VaultSummary, compute_rev_token, detect_high_confidence_secret,
    effective_description, extract_memory_body, extract_memory_header,
    generate_memory_partition_dir_name, generate_memory_slug, normalize_client_slug,
    normalize_one_line, patch_memory_markdown, render_memory_markdown,
};

use crate::indexer::LocalVaultIndex;
use crate::memory_db::{InsertActivityParams, MemoryActivityRow, normalize_win_path_key};
use crate::path_security::{canonicalize_vault_root, is_reparse_or_symlink, resolve_within_vault};
use crate::safe_replace::replace_existing_file_with_backup;
use crate::state_db::{StateDb, VaultRecord};
use crate::storage::LocalVaultStorage;

const DEFAULT_WRITE_RATE_LIMIT: usize = 30;
const WRITE_RATE_WINDOW: Duration = Duration::from_secs(60);

/// Local implementation of [`VaultMemoryPort`] backed by `state.sqlite`, `index.sqlite`,
/// and plain Markdown files under the unified memory bank root.
pub struct LocalMemoryService {
    storage: Arc<LocalVaultStorage>,
    index: Option<Arc<LocalVaultIndex>>,
    state_db: Arc<StateDb>,
    write_lock: Mutex<()>,
    rate_limiter: Mutex<HashMap<ClientId, VecDeque<Instant>>>,
    max_writes_per_window: usize,
    max_entries_per_layer: usize,
}

impl LocalMemoryService {
    pub fn new(storage: Arc<LocalVaultStorage>, index: Option<Arc<LocalVaultIndex>>) -> Self {
        let state_db = storage.state_db();
        Self {
            storage,
            index,
            state_db,
            write_lock: Mutex::new(()),
            rate_limiter: Mutex::new(HashMap::new()),
            max_writes_per_window: DEFAULT_WRITE_RATE_LIMIT,
            max_entries_per_layer: MEMORY_ENTRIES_PER_LAYER_LIMIT,
        }
    }

    fn index_single_path(&self, vault_id: VaultId, relative_path: &str) {
        if let Some(ref idx) = self.index {
            let _ = idx.index_single_path(vault_id, relative_path);
        }
    }

    pub fn with_rate_limit(mut self, max_writes_per_minute: usize) -> Self {
        self.max_writes_per_window = max_writes_per_minute.max(1);
        self
    }

    pub fn with_layer_limit(mut self, max_entries_per_layer: usize) -> Self {
        self.max_entries_per_layer = max_entries_per_layer.max(1);
        self
    }

    pub fn hash_client_token(raw_token: &str) -> String {
        format!("b3:{}", blake3::hash(raw_token.as_bytes()).to_hex())
    }

    fn constant_time_eq(a: &str, b: &str) -> bool {
        let ab = a.as_bytes();
        let bb = b.as_bytes();
        if ab.len() != bb.len() {
            return false;
        }
        let mut diff = 0u8;
        for (x, y) in ab.iter().zip(bb.iter()) {
            diff |= x ^ y;
        }
        diff == 0
    }

    fn check_rate_limit(&self, client_id: ClientId) -> Result<(), CoreError> {
        let mut guard = self
            .rate_limiter
            .lock()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "rate limiter lock poisoned"))?;
        let now = Instant::now();
        let queue = guard.entry(client_id).or_default();
        while let Some(front) = queue.front() {
            if now.duration_since(*front) >= WRITE_RATE_WINDOW {
                queue.pop_front();
            } else {
                break;
            }
        }
        if queue.len() >= self.max_writes_per_window {
            return Err(CoreError::new(
                ErrorCode::Busy,
                format!(
                    "write rate limit exceeded ({} writes per {}s); slow down and consolidate facts",
                    self.max_writes_per_window,
                    WRITE_RATE_WINDOW.as_secs()
                ),
            ));
        }
        queue.push_back(now);
        Ok(())
    }

    // ── Unified Memory Root & Partition Helpers ──────────────────────────────

    fn effective_memory_root(&self) -> Result<(PathBuf, bool), CoreError> {
        let cfg = self.storage.load_user_config()?.config;
        if let Some(custom) = cfg.memory_root_dir.as_deref().map(str::trim)
            && !custom.is_empty()
        {
            return Ok((PathBuf::from(custom), false));
        }
        Ok((self.storage.default_memory_root_dir(), true))
    }

    fn ensure_unified_root_dir(&self, root: &Path) -> Result<PathBuf, CoreError> {
        std::fs::create_dir_all(root).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("无法创建记忆库根目录 `{}`: {err}", root.display()),
            )
        })?;
        let canonical = canonicalize_vault_root(root)?;
        self.state_db
            .check_root_overlaps_active_notes_vault(&canonical)?;
        std::fs::create_dir_all(canonical.join("projects")).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("无法创建项目记忆分区目录: {err}"),
            )
        })?;
        Ok(canonical)
    }

    fn ensure_global_vault(&self) -> Result<VaultSummary, CoreError> {
        let (root_raw, _) = self.effective_memory_root()?;
        let root = self.ensure_unified_root_dir(&root_raw)?;
        let global_dir = root.join("global");
        std::fs::create_dir_all(&global_dir).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("无法创建全局记忆分区: {err}"),
            )
        })?;
        self.storage.open_vault_with_kind_and_name(
            &global_dir,
            VaultKind::Memory,
            Some(MemoryScope::Global),
            Some("全局记忆"),
        )
    }

    fn find_active_global_vault(&self) -> Result<Option<VaultSummary>, CoreError> {
        let (root_raw, _) = self.effective_memory_root()?;
        let root_key = canonicalize_vault_root(&root_raw)
            .ok()
            .map(|p| normalize_win_path_key(&p.to_string_lossy()))
            .unwrap_or_else(|| normalize_win_path_key(&root_raw.to_string_lossy()));
        let vaults = self.storage.list_vaults()?;
        Ok(vaults.into_iter().find(|v| {
            v.available
                && v.kind == VaultKind::Memory
                && v.memory_scope == Some(MemoryScope::Global)
                && path_is_within_root(&normalize_win_path_key(&v.root_path), &root_key)
        }))
    }

    fn build_storage_status(&self) -> Result<MemoryStorageStatus, CoreError> {
        let cfg = self.storage.load_user_config()?.config;
        let (root_raw, is_default) = self.effective_memory_root()?;
        let canonical_opt = canonicalize_vault_root(&root_raw).ok();
        let root_display = canonical_opt
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| root_raw.to_string_lossy().into_owned());
        let root_key = normalize_win_path_key(&root_display);

        let all_vaults = self.storage.list_vaults()?;
        let mut global_vault = None;
        let mut project_vaults = Vec::new();
        for v in all_vaults {
            if !v.available || v.kind != VaultKind::Memory {
                continue;
            }
            if !path_is_within_root(&normalize_win_path_key(&v.root_path), &root_key) {
                continue;
            }
            match v.memory_scope {
                Some(MemoryScope::Global) => global_vault = Some(v),
                Some(MemoryScope::Project) => project_vaults.push(v),
                None => {}
            }
        }
        Ok(MemoryStorageStatus {
            root_path: root_display,
            is_default,
            memory_enabled: cfg.memory_enabled,
            allowed_project_roots: cfg.allowed_project_roots,
            global_vault,
            project_vaults,
        })
    }

    // ── Auth & Scope Enforcement ─────────────────────────────────────────────

    fn enforce_ai_access(&self, auth: &AuthContext) -> Result<Option<AiClientAuth>, CoreError> {
        match auth {
            AuthContext::DesktopAdmin => Ok(None),
            AuthContext::AiClient { client, .. } => {
                let cfg = self.storage.load_user_config()?.config;
                if !cfg.memory_enabled {
                    return Err(CoreError::new(
                        ErrorCode::PermissionDenied,
                        "外部 AI 记忆访问已在设置中关闭（memory_enabled = false）",
                    ));
                }
                let verified = self.verify_client_active(client.client_id)?;
                Ok(Some(verified))
            }
        }
    }

    fn touch_client_if_ai(&self, auth: &AuthContext) {
        if let AuthContext::AiClient {
            client,
            session_project,
        } = auth
        {
            let pid = session_project.project().map(|p| p.project_id);
            let _ = self
                .state_db
                .touch_ai_client_activity(client.client_id, pid);
        }
    }

    /// Ensures external AI only accesses entries inside its own resolved project vault or global vault.
    fn is_entry_visible_to_auth(&self, auth: &AuthContext, entry: &MemoryEntrySummary) -> bool {
        if entry.status != MemoryStatus::Active {
            return false;
        }
        match auth {
            AuthContext::DesktopAdmin => true,
            AuthContext::AiClient {
                session_project, ..
            } => match entry.scope {
                MemoryScope::Global => self
                    .find_active_global_vault()
                    .ok()
                    .flatten()
                    .is_some_and(|g| g.vault_id == entry.vault_id),
                MemoryScope::Project => session_project
                    .project()
                    .is_some_and(|p| p.project_memory_vault_id == entry.vault_id),
            },
        }
    }

    // ── Project Resolution (Authorized Roots + Git Worktree Sharing) ─────────

    fn canonicalize_allowed_roots(&self) -> Result<Vec<PathBuf>, CoreError> {
        let cfg = self.storage.load_user_config()?.config;
        let mut out = Vec::new();
        for raw in &cfg.allowed_project_roots {
            if let Ok(canon) = canonicalize_vault_root(Path::new(raw)) {
                out.push(canon);
            }
        }
        Ok(out)
    }

    fn path_allowed_by_roots(candidate: &Path, allowed_roots: &[PathBuf]) -> bool {
        let cand_key = normalize_win_path_key(&candidate.to_string_lossy());
        allowed_roots.iter().any(|root| {
            let root_key = normalize_win_path_key(&root.to_string_lossy());
            path_is_within_root(&cand_key, &root_key)
        })
    }

    fn resolve_single_candidate_dir(
        &self,
        raw_dir: &str,
        allowed_roots: &[PathBuf],
        require_git_or_known: bool,
        base_source: ProjectResolutionSource,
    ) -> Result<Option<(ProjectSummary, ProjectResolutionSource)>, String> {
        let trimmed = raw_dir.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let path = Path::new(trimmed);
        if !path.exists() || !path.is_dir() {
            return Err(format!("目录不存在或不可访问：{trimmed}"));
        }
        let canonical = canonicalize_vault_root(path)
            .map_err(|e| format!("无法规范化目录 `{trimmed}`：{}", e.message))?;

        if !Self::path_allowed_by_roots(&canonical, allowed_roots) {
            return Err(format!(
                "目录 `{}` 不在已授权的开发目录白名单内，请先在「设置 → AI 与记忆」中添加开发目录",
                canonical.display()
            ));
        }

        // Prevent resolving a directory that overlaps an active personal Notes vault.
        if self
            .state_db
            .check_root_overlaps_active_notes_vault(&canonical)
            .is_err()
        {
            return Err("目标目录与个人笔记库重叠，拒绝绑定项目记忆".to_string());
        }

        // Walk up within allowed roots to find repository root (`.git`) if we're in a subdirectory.
        let (repo_root, git_common_dir) = find_git_repo_within_roots(&canonical, allowed_roots);

        let effective_root = repo_root.unwrap_or_else(|| canonical.clone());
        let effective_key = normalize_win_path_key(&effective_root.to_string_lossy());

        // 1. Check verified Git common dir first so worktrees of the same main repo share memory!
        if let Some(ref common) = git_common_dir {
            let common_key = normalize_win_path_key(&common.to_string_lossy());
            if let Ok(Some(existing)) = self.state_db.find_project_by_git_common_dir(&common_key) {
                let src = if normalize_win_path_key(&existing.code_root_path) != effective_key {
                    ProjectResolutionSource::GitWorktree
                } else {
                    base_source
                };
                return Ok(Some((existing, src)));
            }
        }

        // 2. Exact canonical code root match.
        if let Ok(Some(existing)) = self.state_db.find_project_by_code_root(&effective_key) {
            return Ok(Some((existing, base_source)));
        }

        // 3. For fallback `cwd`, require an actual Git repo (never auto-register an arbitrary folder).
        if require_git_or_known && git_common_dir.is_none() {
            return Err(format!(
                "目录 `{}` 不是已登记项目或 Git 仓库，已进入仅全局模式",
                canonical.display()
            ));
        }

        // 4. Register new project and create its isolated partition under `<memory_root>/projects/`.
        let project_name = effective_root
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("project")
            .to_string();
        let identity_key = git_common_dir
            .as_ref()
            .map(|p| normalize_win_path_key(&p.to_string_lossy()))
            .unwrap_or_else(|| effective_key.clone());

        let (mem_root_raw, _) = self
            .effective_memory_root()
            .map_err(|e| format!("读取记忆库根目录失败：{}", e.message))?;
        let mem_root = self
            .ensure_unified_root_dir(&mem_root_raw)
            .map_err(|e| format!("初始化记忆库根目录失败：{}", e.message))?;

        let dir_name = generate_memory_partition_dir_name(&project_name, &identity_key);
        let partition_dir = mem_root.join("projects").join(&dir_name);
        std::fs::create_dir_all(&partition_dir)
            .map_err(|e| format!("无法创建项目记忆分区目录：{e}"))?;

        let vault = self
            .storage
            .open_vault_with_kind_and_name(
                &partition_dir,
                VaultKind::Memory,
                Some(MemoryScope::Project),
                Some(&project_name),
            )
            .map_err(|e| format!("无法挂载项目记忆分区：{}", e.message))?;

        let project = self
            .state_db
            .insert_project(
                ProjectId::new(),
                &project_name,
                &effective_root.to_string_lossy(),
                git_common_dir
                    .as_deref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .as_deref(),
                vault.vault_id,
            )
            .map_err(|e| format!("登记项目失败：{}", e.message))?;

        Ok(Some((project, base_source)))
    }

    // ── Disk Synchronization, Snapshots & Atomic File Helpers ────────────────

    fn sync_vault_entries_from_disk(&self, vault_id: VaultId) -> Result<(), CoreError> {
        let vault = self.state_db.get_vault(vault_id)?;
        if vault.kind != VaultKind::Memory {
            return Ok(());
        }
        let entries = self
            .state_db
            .list_memory_entries_for_vault(vault_id, false, false)?;
        let mut tracked_paths: HashSet<String> = HashSet::new();
        for entry in entries {
            tracked_paths.insert(entry.relative_path.to_ascii_lowercase());
            let abs = match resolve_within_vault(&vault.root_path, &entry.relative_path, true) {
                Ok(p) => p,
                Err(_) => continue,
            };
            let Ok(bytes) = std::fs::read(&abs) else {
                continue;
            };
            let disk_rev = SourceRevision::from_bytes(&bytes);
            if disk_rev != entry.current_revision
                && let Ok(text) = std::str::from_utf8(&bytes)
            {
                let header = extract_memory_header(text);
                let title = header
                    .h1_title
                    .clone()
                    .unwrap_or_else(|| entry.title.clone());
                let description = effective_description(&header);
                let _ = self
                    .state_db
                    .update_source_revision(entry.source_id, &disk_rev);
                let _ = self.state_db.update_memory_entry_content(
                    entry.memory_id,
                    &title,
                    &description,
                    MemoryAuthorKind::Human,
                    None,
                    &disk_rev,
                );
                self.index_single_path(vault_id, &entry.relative_path);
            }
        }

        // Discover any new hand-created `.md` files dropped directly into the memory vault folder.
        let Ok(read_dir) = std::fs::read_dir(&vault.root_path) else {
            return Ok(());
        };
        for item in read_dir.flatten() {
            let path = item.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_file() || is_reparse_or_symlink(&meta) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.starts_with('.') || !name.to_ascii_lowercase().ends_with(".md") {
                continue;
            }
            if tracked_paths.contains(&name.to_ascii_lowercase()) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            let rev = SourceRevision::from_bytes(&bytes);
            let header = extract_memory_header(text);
            let stem = name.strip_suffix(".md").unwrap_or(name).to_string();
            let title = header.h1_title.clone().unwrap_or(stem);
            let description = effective_description(&header);
            if let Ok(identity) =
                self.state_db
                    .get_or_create_source_identity(vault_id, name, Some(&rev))
                && let Ok(short_id) = self.state_db.allocate_unique_short_id()
            {
                let _ = self.state_db.insert_memory_entry(
                    MemoryId::new(),
                    &short_id,
                    vault_id,
                    identity.source_id,
                    name,
                    &title,
                    &description,
                    false,
                    MemoryAuthorKind::Human,
                    None,
                    &rev,
                );
                self.index_single_path(vault_id, name);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn save_snapshot_before_modify(
        &self,
        vault_root: &Path,
        memory_id: MemoryId,
        vault_id: VaultId,
        source_id: SourceId,
        revision: &SourceRevision,
        bytes: &[u8],
        reason: &str,
    ) -> Result<String, CoreError> {
        let rec_dir = vault_root.join(VAULT_MARKER_DIR).join("recovery");
        std::fs::create_dir_all(&rec_dir).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to create memory recovery directory: {err}"),
            )
        })?;
        let snap_name = format!(
            "mem-snap-{}-{}-{}.md",
            memory_id,
            now_unix_ms(),
            uuid::Uuid::new_v4().simple()
        );
        let snap_path = rec_dir.join(snap_name);
        write_and_sync(&snap_path, bytes)?;
        let snap_str = snap_path.to_string_lossy().into_owned();
        let (_, pruned) = self.state_db.insert_memory_snapshot(
            memory_id,
            vault_id,
            source_id,
            revision,
            &snap_str,
            reason,
            MAX_MEMORY_SNAPSHOTS_PER_ENTRY,
        )?;
        for old in pruned {
            let _ = std::fs::remove_file(old);
        }
        Ok(snap_str)
    }

    fn trash_file_path(vault_root: &Path, memory_id: MemoryId) -> PathBuf {
        vault_root
            .join(VAULT_MARKER_DIR)
            .join("trash")
            .join(format!("{memory_id}.md"))
    }

    fn allocate_unique_slug_path(
        &self,
        vault_root: &Path,
        title: &str,
    ) -> Result<(String, PathBuf), CoreError> {
        let base = generate_memory_slug(title);
        let stem = base.strip_suffix(".md").unwrap_or(&base);
        for suffix in 0..1000u32 {
            let rel = if suffix == 0 {
                base.clone()
            } else {
                format!("{stem}-{suffix}.md")
            };
            let abs = resolve_within_vault(vault_root, &rel, false)?;
            if !abs.exists() {
                return Ok((rel, abs));
            }
        }
        let fallback = format!("entry-{}.md", uuid::Uuid::new_v4().simple());
        let abs = resolve_within_vault(vault_root, &fallback, false)?;
        Ok((fallback, abs))
    }

    fn replace_memory_file_atomic(
        &self,
        abs_path: &Path,
        new_bytes: &[u8],
    ) -> Result<SourceRevision, CoreError> {
        let parent = abs_path.parent().ok_or_else(|| {
            CoreError::new(
                ErrorCode::InvalidPath,
                "memory file has no parent directory",
            )
        })?;
        std::fs::create_dir_all(parent).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to prepare memory directory: {err}"),
            )
        })?;
        let op_id = OperationId::new();
        let tmp = parent.join(format!(".weftleaf-mem-tmp-{op_id}.tmp"));
        write_and_sync(&tmp, new_bytes)?;
        if abs_path.exists() {
            let bak = parent.join(format!(".weftleaf-mem-bak-{op_id}.bak"));
            replace_existing_file_with_backup(abs_path, &tmp, &bak, op_id)?;
            let _ = std::fs::remove_file(&bak);
        } else {
            std::fs::rename(&tmp, abs_path).map_err(|err| {
                let _ = std::fs::remove_file(&tmp);
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed to commit memory file: {err}"),
                )
            })?;
        }
        Ok(SourceRevision::from_bytes(new_bytes))
    }

    fn read_live_entry_bytes(
        &self,
        entry: &MemoryEntrySummary,
    ) -> Result<(PathBuf, Vec<u8>, SourceRevision), CoreError> {
        let vault = self.state_db.get_vault(entry.vault_id)?;
        let abs = resolve_within_vault(&vault.root_path, &entry.relative_path, true)?;
        let bytes = std::fs::read(&abs).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!(
                    "unable to read memory file `{}`: {err}",
                    entry.relative_path
                ),
            )
        })?;
        let rev = SourceRevision::from_bytes(&bytes);
        Ok((abs, bytes, rev))
    }

    fn lookup_entry_by_id_or_short(
        &self,
        id: &str,
    ) -> Result<Option<MemoryEntrySummary>, CoreError> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if let Some(found) = self.state_db.get_memory_entry_by_short_id(trimmed)? {
            return Ok(Some(found));
        }
        if let Ok(uuid_id) = trimmed.parse::<MemoryId>() {
            return self.state_db.get_memory_entry_by_id(uuid_id);
        }
        Ok(None)
    }

    fn find_similar_candidates(
        &self,
        vault_id: VaultId,
        title: &str,
        description: &str,
        exclude_memory_id: Option<MemoryId>,
    ) -> Vec<SimilarMemoryHint> {
        let entries = self
            .state_db
            .list_memory_entries_for_vault(vault_id, false, false)
            .unwrap_or_default();
        let query_tokens = simple_terms(&format!("{title} {description}"));
        if query_tokens.is_empty() {
            return Vec::new();
        }
        let mut scored: Vec<(usize, &MemoryEntrySummary)> = Vec::new();
        for e in &entries {
            if Some(e.memory_id) == exclude_memory_id {
                continue;
            }
            let hay = simple_terms(&format!("{} {}", e.title, e.description));
            let overlap = query_tokens.iter().filter(|t| hay.contains(*t)).count();
            if overlap >= 2 || (query_tokens.len() == 1 && overlap == 1) {
                scored.push((overlap, e));
            }
        }
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then(b.1.updated_at_ms.cmp(&a.1.updated_at_ms))
        });
        scored
            .into_iter()
            .take(3)
            .map(|(_, e)| SimilarMemoryHint {
                id: e.short_id.clone(),
                layer: e.scope,
                title: e.title.clone(),
                description: e.description.clone(),
            })
            .collect()
    }

    fn scope_display_label(&self, scope: MemoryScope, project_name: Option<&str>) -> String {
        match scope {
            MemoryScope::Global => "全局记忆".to_string(),
            MemoryScope::Project => project_name.unwrap_or("项目记忆").to_string(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn perform_move_entry(
        &self,
        entry: &MemoryEntrySummary,
        target_vault: &VaultRecord,
        target_scope: MemoryScope,
        target_project_name: Option<&str>,
        new_bytes: &[u8],
        new_title: &str,
        new_description: &str,
        actor_kind: MemoryAuthorKind,
        client_id: Option<ClientId>,
        client_name: Option<&str>,
    ) -> Result<(MemoryEntrySummary, SourceRevision), CoreError> {
        // Capacity check on target layer.
        let target_count = self
            .state_db
            .count_active_memory_entries(target_vault.vault_id)?;
        if target_count >= self.max_entries_per_layer {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!(
                    "目标分区已达到 {} 条记忆上限，请先合并或清理旧条目",
                    self.max_entries_per_layer
                ),
            ));
        }

        let source_vault = self.state_db.get_vault(entry.vault_id)?;
        let (old_abs, old_bytes, old_rev) = self.read_live_entry_bytes(entry)?;
        let snap_path = self.save_snapshot_before_modify(
            &source_vault.root_path,
            entry.memory_id,
            entry.vault_id,
            entry.source_id,
            &old_rev,
            &old_bytes,
            "move_backup",
        )?;

        let (new_rel, new_abs) =
            self.allocate_unique_slug_path(&target_vault.root_path, new_title)?;
        let new_rev = self.replace_memory_file_atomic(&new_abs, new_bytes)?;

        // Remove old file from source vault so it never lingers in both layers.
        let _ = std::fs::remove_file(&old_abs);
        let _ = self
            .state_db
            .mark_source_deleted_by_path(entry.vault_id, &entry.relative_path);

        let new_identity = self.state_db.get_or_create_source_identity(
            target_vault.vault_id,
            &new_rel,
            Some(&new_rev),
        )?;

        let moved = self.state_db.move_memory_entry(
            entry.memory_id,
            target_vault.vault_id,
            new_identity.source_id,
            &new_rel,
            new_title,
            new_description,
            actor_kind,
            client_id,
            &new_rev,
        )?;

        self.index_single_path(entry.vault_id, &entry.relative_path);
        self.index_single_path(target_vault.vault_id, &new_rel);

        let actor_label = client_name.unwrap_or("你");
        let from_label = self.scope_display_label(entry.scope, entry.project_name.as_deref());
        let to_label = self.scope_display_label(target_scope, target_project_name);
        let summary_zh = format!("{actor_label} 将〈{new_title}〉从 {from_label} 移至 {to_label}");
        let _ = self.state_db.insert_memory_activity(InsertActivityParams {
            memory_id: entry.memory_id,
            short_id: &entry.short_id,
            title: new_title,
            action: MemoryActivityAction::Move,
            actor_kind,
            client_id,
            client_name,
            from_vault_id: Some(entry.vault_id),
            to_vault_id: Some(target_vault.vault_id),
            from_scope: Some(entry.scope),
            to_scope: Some(target_scope),
            from_project_name: entry.project_name.as_deref(),
            to_project_name: target_project_name,
            from_relative_path: Some(&entry.relative_path),
            to_relative_path: Some(&new_rel),
            before_snapshot_path: Some(&snap_path),
            after_revision: Some(&new_rev),
            summary_zh: &summary_zh,
        });

        Ok((moved, new_rev))
    }

    fn perform_trash_entry(
        &self,
        entry: &MemoryEntrySummary,
        actor_kind: MemoryAuthorKind,
        client_id: Option<ClientId>,
        client_name: Option<&str>,
    ) -> Result<MemoryEntrySummary, CoreError> {
        let vault = self.state_db.get_vault(entry.vault_id)?;
        let (abs, bytes, rev) = self.read_live_entry_bytes(entry)?;
        let snap_path = self.save_snapshot_before_modify(
            &vault.root_path,
            entry.memory_id,
            entry.vault_id,
            entry.source_id,
            &rev,
            &bytes,
            "trash_backup",
        )?;

        let trash_path = Self::trash_file_path(&vault.root_path, entry.memory_id);
        if let Some(parent) = trash_path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed to create memory trash dir: {err}"),
                )
            })?;
        }
        write_and_sync(&trash_path, &bytes)?;
        let _ = std::fs::remove_file(&abs);
        let _ = self
            .state_db
            .mark_source_deleted_by_path(entry.vault_id, &entry.relative_path);

        let trashed = self
            .state_db
            .mark_memory_trashed(entry.memory_id, actor_kind, client_id)?;
        self.index_single_path(entry.vault_id, &entry.relative_path);

        let actor_label = client_name.unwrap_or("你");
        let scope_label = self.scope_display_label(entry.scope, entry.project_name.as_deref());
        let summary_zh = format!(
            "{actor_label} 将 {scope_label} 的〈{}〉移入回收站",
            entry.title
        );
        let _ = self.state_db.insert_memory_activity(InsertActivityParams {
            memory_id: entry.memory_id,
            short_id: &entry.short_id,
            title: &entry.title,
            action: MemoryActivityAction::Forget,
            actor_kind,
            client_id,
            client_name,
            from_vault_id: Some(entry.vault_id),
            to_vault_id: Some(entry.vault_id),
            from_scope: Some(entry.scope),
            to_scope: Some(entry.scope),
            from_project_name: entry.project_name.as_deref(),
            to_project_name: entry.project_name.as_deref(),
            from_relative_path: Some(&entry.relative_path),
            to_relative_path: Some(&entry.relative_path),
            before_snapshot_path: Some(&snap_path),
            after_revision: None,
            summary_zh: &summary_zh,
        });

        Ok(trashed)
    }

    fn verify_activity_still_undoable(
        &self,
        row: &MemoryActivityRow,
    ) -> Result<MemoryEntrySummary, CoreError> {
        if row.entry.undone_at_ms.is_some() {
            return Err(CoreError::new(
                ErrorCode::RevisionConflict,
                "该变更已经撤销过",
            ));
        }
        let current = self
            .state_db
            .get_memory_entry_by_id(row.entry.memory_id)?
            .ok_or_else(|| {
                CoreError::new(ErrorCode::NotFound, "对应记忆条目已被永久删除，无法撤销")
            })?;

        match row.entry.action {
            MemoryActivityAction::Forget => {
                if current.status != MemoryStatus::Trashed {
                    return Err(CoreError::new(
                        ErrorCode::RevisionConflict,
                        "该条目已被恢复或再次修改，无法一键撤销",
                    ));
                }
            }
            MemoryActivityAction::Remember
            | MemoryActivityAction::Update
            | MemoryActivityAction::HumanEdit
            | MemoryActivityAction::Move => {
                if current.status != MemoryStatus::Active {
                    return Err(CoreError::new(
                        ErrorCode::RevisionConflict,
                        "该条目当前不在活跃状态，无法一键撤销",
                    ));
                }
                if let Some(expected_vault) = row.to_vault_id
                    && current.vault_id != expected_vault
                {
                    return Err(CoreError::new(
                        ErrorCode::RevisionConflict,
                        "该条目在此操作后又被移动过，无法一键撤销",
                    ));
                }
                let (_, _, live_rev) = self.read_live_entry_bytes(&current)?;
                if let Some(ref expected_after) = row.after_revision
                    && &live_rev != expected_after
                {
                    return Err(CoreError::new(
                        ErrorCode::RevisionConflict,
                        "该条目在此操作后又被修改过，无法一键撤销；请打开条目查看版本历史",
                    ));
                }
            }
            MemoryActivityAction::Restore | MemoryActivityAction::Undo => {
                return Err(CoreError::new(
                    ErrorCode::InvalidPath,
                    "该类型的记录不支持一键撤销",
                ));
            }
        }
        Ok(current)
    }
}

impl VaultMemoryPort for LocalMemoryService {
    // ── Client Authentication & Session Project Resolution ───────────────────

    fn authenticate_client(
        &self,
        client_slug: &str,
        raw_token: &str,
    ) -> Result<AiClientAuth, CoreError> {
        let slug = normalize_client_slug(client_slug)?;
        let row = self
            .state_db
            .get_ai_client_row_by_slug(&slug)?
            .ok_or_else(|| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("未找到 AI 客户端 `{slug}`，请先在「设置 → AI 与记忆」中添加"),
                )
            })?;
        if row.summary.status != AiClientStatus::Active {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!("AI 客户端 `{slug}` 已被撤销"),
            ));
        }
        let provided_hash = Self::hash_client_token(raw_token.trim());
        if !Self::constant_time_eq(&row.token_hash, &provided_hash) {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                "客户端令牌校验失败",
            ));
        }
        Ok(AiClientAuth {
            client_id: row.summary.client_id,
            slug: row.summary.slug,
            display_name: row.summary.display_name,
        })
    }

    fn verify_client_active(&self, client_id: ClientId) -> Result<AiClientAuth, CoreError> {
        let row = self
            .state_db
            .get_ai_client_row_by_id(client_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::PermissionDenied, "AI 客户端不存在"))?;
        if row.summary.status != AiClientStatus::Active {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!("AI 客户端 `{}` 已被撤销", row.summary.slug),
            ));
        }
        Ok(AiClientAuth {
            client_id: row.summary.client_id,
            slug: row.summary.slug,
            display_name: row.summary.display_name,
        })
    }

    fn resolve_session_project(
        &self,
        auth: &AuthContext,
        req: &ResolveSessionProjectRequest,
    ) -> Result<SessionProjectContext, CoreError> {
        let _ = self.enforce_ai_access(auth)?;
        let allowed_roots = self.canonicalize_allowed_roots()?;
        if allowed_roots.is_empty() {
            return Ok(SessionProjectContext::GlobalOnly {
                reason: "尚未配置允许自动识别的开发目录，请前往「设置 → AI 与记忆」添加（如 E:\\code）；当前会话仅可使用全局记忆".to_string(),
            });
        }

        // Priority 1: Explicit `--project-root` from host launcher config.
        if let Some(ref explicit) = req.explicit_project_root
            && !explicit.trim().is_empty()
        {
            return match self.resolve_single_candidate_dir(
                explicit,
                &allowed_roots,
                false,
                ProjectResolutionSource::ExplicitFlag,
            ) {
                Ok(Some((project, source))) => {
                    if let Some(client) = auth.ai_client() {
                        let _ = self
                            .state_db
                            .touch_ai_client_activity(client.client_id, Some(project.project_id));
                    }
                    Ok(SessionProjectContext::Resolved { project, source })
                }
                Ok(None) => Ok(SessionProjectContext::GlobalOnly {
                    reason: "未提供有效的项目根目录，当前会话仅使用全局记忆".to_string(),
                }),
                Err(reason) => Ok(SessionProjectContext::GlobalOnly { reason }),
            };
        }

        // Priority 2: MCP `roots/list` (when host supports roots, NEVER guess via `cwd` on ambiguity!).
        let non_empty_roots: Vec<&str> = req
            .roots
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !non_empty_roots.is_empty() {
            let mut resolved_projects: Vec<(ProjectSummary, ProjectResolutionSource)> = Vec::new();
            let mut last_err: Option<String> = None;
            for root_str in &non_empty_roots {
                match self.resolve_single_candidate_dir(
                    root_str,
                    &allowed_roots,
                    false,
                    ProjectResolutionSource::McpRoots,
                ) {
                    Ok(Some((proj, src))) => {
                        if !resolved_projects
                            .iter()
                            .any(|(p, _)| p.project_id == proj.project_id)
                        {
                            resolved_projects.push((proj, src));
                        }
                    }
                    Ok(None) => {}
                    Err(e) => last_err = Some(e),
                }
            }
            if resolved_projects.len() == 1 {
                let (project, source) = resolved_projects.remove(0);
                if let Some(client) = auth.ai_client() {
                    let _ = self
                        .state_db
                        .touch_ai_client_activity(client.client_id, Some(project.project_id));
                }
                return Ok(SessionProjectContext::Resolved { project, source });
            }
            if resolved_projects.len() > 1 {
                return Ok(SessionProjectContext::GlobalOnly {
                    reason: format!(
                        "当前会话同时打开了 {} 个代码仓库，无法唯一确定项目分区；已进入仅全局模式",
                        resolved_projects.len()
                    ),
                });
            }
            return Ok(SessionProjectContext::GlobalOnly {
                reason: last_err.unwrap_or_else(|| {
                    "当前工作区目录不在已授权的开发目录内，已进入仅全局模式".to_string()
                }),
            });
        }

        // Priority 3: Trusted bridge startup `cwd` (strictly requires authorized root + Git repo or registered project).
        if let Some(ref cwd) = req.cwd
            && !cwd.trim().is_empty()
        {
            return match self.resolve_single_candidate_dir(
                cwd,
                &allowed_roots,
                true,
                ProjectResolutionSource::LauncherCwd,
            ) {
                Ok(Some((project, source))) => {
                    if let Some(client) = auth.ai_client() {
                        let _ = self
                            .state_db
                            .touch_ai_client_activity(client.client_id, Some(project.project_id));
                    }
                    Ok(SessionProjectContext::Resolved { project, source })
                }
                Ok(None) => Ok(SessionProjectContext::GlobalOnly {
                    reason: "未检测到工作目录，当前会话仅使用全局记忆".to_string(),
                }),
                Err(reason) => Ok(SessionProjectContext::GlobalOnly { reason }),
            };
        }

        Ok(SessionProjectContext::GlobalOnly {
            reason: "宿主未提供工作区目录，当前会话仅使用全局记忆".to_string(),
        })
    }

    // ── Settings: Storage Root, Switch, Allowed Dev Roots & Clients ──────────

    fn get_memory_storage_status(&self) -> Result<MemoryStorageStatus, CoreError> {
        self.build_storage_status()
    }

    fn configure_memory_storage(
        &self,
        req: &ConfigureMemoryStorageRequest,
    ) -> Result<MemoryStorageStatus, CoreError> {
        let mut cfg = self.storage.load_user_config()?.config;

        if let Some(ref root_opt) = req.root_dir {
            match root_opt {
                Some(raw) if !raw.trim().is_empty() => {
                    let canonical = self.ensure_unified_root_dir(Path::new(raw.trim()))?;
                    cfg.memory_root_dir = Some(canonical.to_string_lossy().into_owned());
                }
                _ => {
                    let default_root = self.storage.default_memory_root_dir();
                    let _ = self.ensure_unified_root_dir(&default_root)?;
                    cfg.memory_root_dir = None;
                }
            }
        }

        if let Some(enabled) = req.memory_enabled {
            cfg.memory_enabled = enabled;
        }

        if let Some(ref raw_roots) = req.allowed_project_roots {
            let mut validated = Vec::new();
            for item in raw_roots {
                let trimmed = item.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let p = Path::new(trimmed);
                if !p.exists() || !p.is_dir() {
                    return Err(CoreError::new(
                        ErrorCode::InvalidPath,
                        format!("开发目录不存在或不是文件夹：`{trimmed}`"),
                    ));
                }
                let canon = canonicalize_vault_root(p)?;
                self.state_db
                    .check_root_overlaps_active_notes_vault(&canon)?;
                validated.push(canon.to_string_lossy().into_owned());
            }
            cfg.allowed_project_roots = validated;
        }

        self.storage.save_user_config(&cfg)?;
        self.build_storage_status()
    }

    fn ensure_memory_partition(
        &self,
        req: &EnsureMemoryPartitionRequest,
    ) -> Result<VaultSummary, CoreError> {
        match req.scope {
            MemoryScope::Global => self.ensure_global_vault(),
            MemoryScope::Project => {
                let name = req
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::new(ErrorCode::InvalidPath, "项目记忆分区名称不能为空")
                    })?;
                let (root_raw, _) = self.effective_memory_root()?;
                let root = self.ensure_unified_root_dir(&root_raw)?;
                let dir_name = generate_memory_partition_dir_name(name, name);
                let dir = root.join("projects").join(dir_name);
                std::fs::create_dir_all(&dir).map_err(|err| {
                    CoreError::new(
                        ErrorCode::PermissionDenied,
                        format!("无法创建项目分区目录: {err}"),
                    )
                })?;
                self.storage.open_vault_with_kind_and_name(
                    &dir,
                    VaultKind::Memory,
                    Some(MemoryScope::Project),
                    Some(name),
                )
            }
        }
    }

    fn list_projects(&self) -> Result<Vec<ProjectSummary>, CoreError> {
        self.state_db.list_projects()
    }

    fn relocate_project(&self, req: &RelocateProjectRequest) -> Result<ProjectSummary, CoreError> {
        let path = Path::new(req.new_code_root_path.trim());
        if !path.exists() || !path.is_dir() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!("新项目目录不存在：`{}`", req.new_code_root_path),
            ));
        }
        let canon = canonicalize_vault_root(path)?;
        self.state_db
            .check_root_overlaps_active_notes_vault(&canon)?;
        let (_, git_common) = find_git_repo_within_roots(&canon, std::slice::from_ref(&canon));
        self.state_db.relocate_project(
            req.project_id,
            &canon.to_string_lossy(),
            git_common
                .as_deref()
                .map(|p| p.to_string_lossy().into_owned())
                .as_deref(),
            req.new_name.as_deref(),
        )
    }

    fn create_ai_client(&self, req: &CreateAiClientRequest) -> Result<CreatedAiClient, CoreError> {
        let base_slug = match req.slug.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => normalize_client_slug(s)?,
            None => req.preset.default_slug().to_string(),
        };
        let display_name = req
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| req.preset.default_display_name())
            .to_string();

        // Allocate unique slug if user adds a second client of the same preset (e.g. `codex-2`).
        let mut chosen_slug = base_slug.clone();
        for n in 2..=99 {
            if self
                .state_db
                .get_ai_client_row_by_slug(&chosen_slug)?
                .is_none()
            {
                break;
            }
            chosen_slug = format!("{base_slug}-{n}");
        }

        let raw_token = format!(
            "wfc_{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let token_hash = Self::hash_client_token(&raw_token);
        let client = self.state_db.insert_ai_client(
            ClientId::new(),
            &chosen_slug,
            &display_name,
            req.preset,
            &token_hash,
        )?;
        Ok(CreatedAiClient { client, raw_token })
    }

    fn revoke_ai_client(&self, client_id: ClientId) -> Result<AiClientSummary, CoreError> {
        self.state_db.revoke_ai_client(client_id)
    }

    fn list_ai_clients(&self) -> Result<Vec<AiClientSummary>, CoreError> {
        self.state_db.list_ai_clients()
    }

    // ── 5 AI Memory Operations ───────────────────────────────────────────────

    fn list_memories(
        &self,
        auth: &AuthContext,
        req: &ListMemoriesRequest,
    ) -> Result<ListMemoriesResponse, CoreError> {
        let _ = self.enforce_ai_access(auth)?;
        self.touch_client_if_ai(auth);

        let session_proj = auth.session_project().and_then(|s| s.project());
        let unresolved_reason = auth
            .session_project()
            .and_then(|s| s.unresolved_reason())
            .map(ToString::to_string);

        if req.layer == Some(MemoryScope::Project)
            && session_proj.is_none()
            && !auth.is_desktop_admin()
        {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!(
                    "project_unresolved: {}",
                    unresolved_reason
                        .as_deref()
                        .unwrap_or("当前会话未定位到已授权的代码项目")
                ),
            ));
        }

        let include_project = matches!(req.layer, None | Some(MemoryScope::Project));
        let include_global = matches!(req.layer, None | Some(MemoryScope::Global));

        let global_vault = if include_global {
            self.find_active_global_vault()?
        } else {
            None
        };
        let project_vault_id = if include_project {
            session_proj.map(|p| p.project_memory_vault_id)
        } else {
            None
        };

        if let Some(vid) = project_vault_id {
            let _ = self.sync_vault_entries_from_disk(vid);
        }
        if let Some(ref gv) = global_vault {
            let _ = self.sync_vault_entries_from_disk(gv.vault_id);
        }

        let query = req
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        // Search mode (`query` present): FTS5 (CJK + code symbols) merged with live title/desc/body match.
        if let Some(q) = query {
            let offset = parse_offset_cursor(req.cursor.as_deref());
            let mut matched: Vec<(i32, ListMemoriesItem)> = Vec::new();
            let mut project_total = 0usize;
            let mut global_total = 0usize;

            let vaults_to_search: Vec<(VaultId, MemoryScope)> = [
                project_vault_id.map(|v| (v, MemoryScope::Project)),
                global_vault
                    .as_ref()
                    .map(|v| (v.vault_id, MemoryScope::Global)),
            ]
            .into_iter()
            .flatten()
            .collect();

            let q_lower = q.to_ascii_lowercase();
            let q_words: Vec<&str> = q_lower.split_whitespace().collect();

            for (vid, scope) in vaults_to_search {
                let entries = self
                    .state_db
                    .list_memory_entries_for_vault(vid, false, false)?;
                if scope == MemoryScope::Project {
                    project_total = entries.len();
                } else {
                    global_total = entries.len();
                }

                // FTS hits from `index.sqlite` (gives rich CJK/camelCase matching + snippet).
                let mut fts_by_source: HashMap<SourceId, (i32, String)> = HashMap::new();
                if let Some(ref idx) = self.index
                    && let Ok(resp) = idx.search_notes(&SearchNotesRequest {
                        vault_id: vid,
                        query: q.to_string(),
                        tag_filter: None,
                        limit: Some(MAX_MEMORY_LIST_LIMIT),
                        cursor: None,
                    })
                {
                    for (rank, hit) in resp.hits.into_iter().enumerate() {
                        fts_by_source.insert(hit.source_id, (1000 - rank as i32, hit.snippet));
                    }
                }

                for entry in entries {
                    // Never expose entries whose current disk content contains a leaked secret.
                    let Ok((_, bytes, _)) = self.read_live_entry_bytes(&entry) else {
                        continue;
                    };
                    let Ok(raw_text) = std::str::from_utf8(&bytes) else {
                        continue;
                    };
                    if detect_high_confidence_secret(raw_text).is_some() {
                        continue;
                    }

                    if let Some((score, snippet)) = fts_by_source.get(&entry.source_id) {
                        matched.push((
                            *score,
                            ListMemoriesItem {
                                id: entry.short_id,
                                layer: scope,
                                title: entry.title,
                                description: entry.description,
                                protected: entry.protected,
                                updated_at_ms: entry.updated_at_ms,
                                excerpt: Some(snippet.clone()),
                            },
                        ));
                        continue;
                    }

                    // Immediate fallback scan so freshly written memories are recallable even before FTS catches up.
                    let hay = format!(
                        "{}\n{}\n{}\n{}",
                        entry.short_id, entry.title, entry.description, raw_text
                    )
                    .to_ascii_lowercase();
                    if q_words.iter().all(|w| hay.contains(w)) {
                        let excerpt = extract_short_excerpt(raw_text, q);
                        matched.push((
                            100,
                            ListMemoriesItem {
                                id: entry.short_id,
                                layer: scope,
                                title: entry.title,
                                description: entry.description,
                                protected: entry.protected,
                                updated_at_ms: entry.updated_at_ms,
                                excerpt: Some(excerpt),
                            },
                        ));
                    }
                }
            }

            matched.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then(b.1.updated_at_ms.cmp(&a.1.updated_at_ms))
                    .then(a.1.id.cmp(&b.1.id))
            });

            let page_size = DEFAULT_MEMORY_LIST_LIMIT;
            let total_matches = matched.len();
            let page: Vec<ListMemoriesItem> = matched
                .into_iter()
                .skip(offset)
                .take(page_size)
                .map(|(_, item)| item)
                .collect();
            let next_offset = offset + page.len();
            let next_cursor = (next_offset < total_matches).then(|| format!("off:{next_offset}"));

            return Ok(ListMemoriesResponse {
                project_name: session_proj.map(|p| p.name.clone()),
                project_unresolved_reason: unresolved_reason,
                project_total,
                global_total,
                project_omitted: 0,
                global_omitted: 0,
                items: page,
                next_cursor,
                truncated: next_offset < total_matches,
            });
        }

        // Index browse mode (no `query`): Kettu-style compact index with ~12 KiB budget split
        // fairly across project and global layers (newest first, each guaranteed half the budget).
        let budget = req
            .max_output_bytes
            .unwrap_or(MEMORY_LIST_INDEX_MAX_BYTES)
            .clamp(1024, MAX_MEMORY_OUTPUT_BYTES);
        let offset = parse_offset_cursor(req.cursor.as_deref());

        let filter_safe = |entries: Vec<MemoryEntrySummary>| -> Vec<ListMemoriesItem> {
            entries
                .into_iter()
                .filter_map(|e| {
                    let (_, bytes, _) = self.read_live_entry_bytes(&e).ok()?;
                    let text = std::str::from_utf8(&bytes).ok()?;
                    if detect_high_confidence_secret(text).is_some() {
                        return None;
                    }
                    Some(ListMemoriesItem {
                        id: e.short_id,
                        layer: e.scope,
                        title: e.title,
                        description: e.description,
                        protected: e.protected,
                        updated_at_ms: e.updated_at_ms,
                        excerpt: None,
                    })
                })
                .collect()
        };

        let proj_all = match project_vault_id {
            Some(vid) => filter_safe(
                self.state_db
                    .list_memory_entries_for_vault(vid, false, false)?,
            ),
            None => Vec::new(),
        };
        let glob_all = match global_vault {
            Some(ref gv) => filter_safe(self.state_db.list_memory_entries_for_vault(
                gv.vault_id,
                false,
                false,
            )?),
            None => Vec::new(),
        };

        let project_total = proj_all.len();
        let global_total = glob_all.len();

        let proj_slice: Vec<ListMemoriesItem> = proj_all.into_iter().skip(offset).collect();
        let glob_slice: Vec<ListMemoriesItem> = glob_all.into_iter().skip(offset).collect();

        let proj_bytes_need: usize = proj_slice.iter().map(estimate_index_item_bytes).sum();
        let glob_bytes_need: usize = glob_slice.iter().map(estimate_index_item_bytes).sum();

        let glob_budget =
            glob_bytes_need.min((budget / 2).max(budget.saturating_sub(proj_bytes_need)));
        let proj_budget = budget.saturating_sub(glob_budget);

        let (proj_kept, proj_omitted) = fit_items_in_budget(proj_slice, proj_budget);
        let (glob_kept, glob_omitted) = fit_items_in_budget(glob_slice, glob_budget);

        let mut items = proj_kept;
        items.extend(glob_kept);

        let truncated = proj_omitted > 0 || glob_omitted > 0;
        let next_cursor = truncated.then(|| format!("off:{}", offset + items.len().max(1)));

        Ok(ListMemoriesResponse {
            project_name: session_proj.map(|p| p.name.clone()),
            project_unresolved_reason: unresolved_reason,
            project_total,
            global_total,
            project_omitted: proj_omitted,
            global_omitted: glob_omitted,
            items,
            next_cursor,
            truncated,
        })
    }

    fn read_memory(
        &self,
        auth: &AuthContext,
        req: &ReadMemoryRequest,
    ) -> Result<ReadMemoryResponse, CoreError> {
        let _ = self.enforce_ai_access(auth)?;
        self.touch_client_if_ai(auth);

        let entry = self.lookup_entry_by_id_or_short(&req.id)?.ok_or_else(|| {
            CoreError::new(
                ErrorCode::NotFound,
                format!(
                    "未找到记忆条目 `{}`；请先调用 list_memories 查看可用 ID",
                    req.id
                ),
            )
        })?;

        if !self.is_entry_visible_to_auth(auth, &entry) {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                format!("当前会话范围内不存在记忆条目 `{}`", req.id),
            ));
        }

        let (_, bytes, live_rev) = self.read_live_entry_bytes(&entry)?;
        let raw_text = String::from_utf8(bytes).map_err(|_| {
            CoreError::new(
                ErrorCode::UnsupportedEncoding,
                "记忆文件不是有效的 UTF-8 文本",
            )
        })?;

        if let Some(secret_kind) = detect_high_confidence_secret(&raw_text) {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "该记忆条目当前文本疑似包含敏感凭据（{secret_kind}），已阻止读取；请在桌面端手动清理后再试"
                ),
            ));
        }

        let header = extract_memory_header(&raw_text);
        let title = header
            .h1_title
            .clone()
            .unwrap_or_else(|| entry.title.clone());
        let description = effective_description(&header);
        let full_body = extract_memory_body(&raw_text);

        let cap = req
            .max_output_bytes
            .unwrap_or(DEFAULT_MEMORY_MAX_OUTPUT_BYTES)
            .clamp(512, MAX_MEMORY_OUTPUT_BYTES);
        let (body, truncated) = truncate_utf8_bytes(&full_body, cap);
        let rev = compute_rev_token(entry.memory_id, &live_rev);
        let author = match entry.author_kind {
            MemoryAuthorKind::Human => "the user".to_string(),
            MemoryAuthorKind::AiClient => entry
                .source_client_name
                .clone()
                .unwrap_or_else(|| "ai".to_string()),
        };

        Ok(ReadMemoryResponse {
            id: entry.short_id,
            layer: entry.scope,
            project_name: entry.project_name,
            title,
            description,
            body,
            rev,
            protected: entry.protected,
            author,
            updated_at_ms: entry.updated_at_ms,
            truncated,
        })
    }

    fn remember(
        &self,
        auth: &AuthContext,
        req: &RememberRequest,
    ) -> Result<RememberResponse, CoreError> {
        let client_opt = self.enforce_ai_access(auth)?;
        self.touch_client_if_ai(auth);

        // Transport-level retry idempotency check.
        if let (Some(client), Some(op_id)) = (
            client_opt.as_ref(),
            req.op_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) && let Some(cached_json) = self.state_db.lookup_op_receipt(client.client_id, op_id)?
            && let Ok(cached) = serde_json::from_str::<RememberResponse>(&cached_json)
        {
            return Ok(cached);
        }

        if let Some(ref client) = client_opt {
            self.check_rate_limit(client.client_id)?;
        }

        let title = normalize_one_line(&req.title);
        let description = normalize_one_line(&req.description);
        let body = req.body.trim();
        if title.is_empty() {
            return Err(CoreError::new(ErrorCode::InvalidPath, "title 不能为空"));
        }
        if title.chars().count() > MEMORY_TITLE_MAX_CHARS {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!("title 长度不能超过 {MEMORY_TITLE_MAX_CHARS} 字符"),
            ));
        }
        if description.chars().count() > MEMORY_DESCRIPTION_MAX_CHARS {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!("description 长度不能超过 {MEMORY_DESCRIPTION_MAX_CHARS} 字符"),
            ));
        }
        if body.len() > MEMORY_BODY_MAX_BYTES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!("body 大小不能超过 {MEMORY_BODY_MAX_BYTES} 字节"),
            ));
        }

        if let Some(secret_kind) =
            detect_high_confidence_secret(&format!("{title}\n{description}\n{body}"))
        {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!("检测到疑似敏感凭据（{secret_kind}），记忆库绝不保存密钥或密码"),
            ));
        }

        // Resolve target layer strictly: never silently redirect an unresolved project write to global!
        let session_proj = auth.session_project().and_then(|s| s.project());
        let unresolved_reason = auth.session_project().and_then(|s| s.unresolved_reason());

        let (target_scope, target_vault, project_name) = match req.layer {
            Some(MemoryScope::Global) => {
                let gv = self.ensure_global_vault()?;
                (
                    MemoryScope::Global,
                    self.state_db.get_vault(gv.vault_id)?,
                    None,
                )
            }
            Some(MemoryScope::Project) | None => {
                let Some(proj) = session_proj else {
                    return Err(CoreError::new(
                        ErrorCode::InvalidPath,
                        format!(
                            "project_unresolved: {}。若这是适用于所有项目的个人偏好，请显式传入 layer=\"global\"。",
                            unresolved_reason.unwrap_or("当前会话未定位到已授权的代码项目")
                        ),
                    ));
                };
                let vault = self.state_db.get_vault(proj.project_memory_vault_id)?;
                (MemoryScope::Project, vault, Some(proj.name.clone()))
            }
        };

        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "memory write lock poisoned"))?;

        // Check exact title+body deduplication in target layer first.
        let existing_entries =
            self.state_db
                .list_memory_entries_for_vault(target_vault.vault_id, false, false)?;
        for existing in &existing_entries {
            if existing.title.eq_ignore_ascii_case(&title)
                && let Ok((_, bytes, live_rev)) = self.read_live_entry_bytes(existing)
                && let Ok(raw) = std::str::from_utf8(&bytes)
                && extract_memory_body(raw).trim() == body
            {
                let resp = RememberResponse {
                    id: existing.short_id.clone(),
                    layer: target_scope,
                    project_name,
                    rev: compute_rev_token(existing.memory_id, &live_rev),
                    deduplicated: true,
                    similar_hints: Vec::new(),
                };
                return Ok(resp);
            }
        }

        // Enforce per-layer 300-entry limit (never silently evict!).
        if existing_entries.len() >= self.max_entries_per_layer {
            let all_protected = existing_entries.iter().all(|e| e.protected);
            if all_protected {
                return Err(CoreError::new(
                    ErrorCode::TooLarge,
                    format!(
                        "该层记忆已达 {} 条上限且全部处于人工保护状态，需要人工在桌面端清理后再新增",
                        self.max_entries_per_layer
                    ),
                ));
            }
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!(
                    "该层记忆已达 {} 条上限。请先调用 list_memories 清理过期条目（forget_memory）或合并重复条目（update_memory + forget_memory），再保存新记忆",
                    self.max_entries_per_layer
                ),
            ));
        }

        let similar_hints =
            self.find_similar_candidates(target_vault.vault_id, &title, &description, None);

        let rendered = render_memory_markdown(&title, &description, body);
        let (rel_path, abs_path) =
            self.allocate_unique_slug_path(&target_vault.root_path, &title)?;
        let new_rev = self.replace_memory_file_atomic(&abs_path, rendered.as_bytes())?;
        let identity = self.state_db.get_or_create_source_identity(
            target_vault.vault_id,
            &rel_path,
            Some(&new_rev),
        )?;

        let memory_id = MemoryId::new();
        let short_id = self.state_db.allocate_unique_short_id()?;
        let (author_kind, client_id, client_name) = match client_opt.as_ref() {
            Some(c) => (
                MemoryAuthorKind::AiClient,
                Some(c.client_id),
                Some(c.display_name.as_str()),
            ),
            None => (MemoryAuthorKind::Human, None, None),
        };

        self.state_db.insert_memory_entry(
            memory_id,
            &short_id,
            target_vault.vault_id,
            identity.source_id,
            &rel_path,
            &title,
            &description,
            false,
            author_kind,
            client_id,
            &new_rev,
        )?;
        self.index_single_path(target_vault.vault_id, &rel_path);

        let actor_label = client_name.unwrap_or("你");
        let scope_label = self.scope_display_label(target_scope, project_name.as_deref());
        let summary_zh = format!("{actor_label} 在 {scope_label} 新增了〈{title}〉");
        let _ = self.state_db.insert_memory_activity(InsertActivityParams {
            memory_id,
            short_id: &short_id,
            title: &title,
            action: MemoryActivityAction::Remember,
            actor_kind: author_kind,
            client_id,
            client_name,
            from_vault_id: None,
            to_vault_id: Some(target_vault.vault_id),
            from_scope: None,
            to_scope: Some(target_scope),
            from_project_name: None,
            to_project_name: project_name.as_deref(),
            from_relative_path: None,
            to_relative_path: Some(&rel_path),
            before_snapshot_path: None,
            after_revision: Some(&new_rev),
            summary_zh: &summary_zh,
        });

        let resp = RememberResponse {
            id: short_id,
            layer: target_scope,
            project_name,
            rev: compute_rev_token(memory_id, &new_rev),
            deduplicated: false,
            similar_hints,
        };

        if let (Some(client), Some(op_id)) = (
            client_opt.as_ref(),
            req.op_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) && let Ok(json) = serde_json::to_string(&resp)
        {
            let _ = self
                .state_db
                .record_op_receipt(client.client_id, op_id, &json);
        }

        Ok(resp)
    }

    fn update_memory(
        &self,
        auth: &AuthContext,
        req: &UpdateMemoryRequest,
    ) -> Result<UpdateMemoryResponse, CoreError> {
        let client_opt = self.enforce_ai_access(auth)?;
        self.touch_client_if_ai(auth);

        if let (Some(client), Some(op_id)) = (
            client_opt.as_ref(),
            req.op_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) && let Some(cached_json) = self.state_db.lookup_op_receipt(client.client_id, op_id)?
            && let Ok(cached) = serde_json::from_str::<UpdateMemoryResponse>(&cached_json)
        {
            return Ok(cached);
        }

        if let Some(ref client) = client_opt {
            self.check_rate_limit(client.client_id)?;
        }

        if req.title.is_none()
            && req.description.is_none()
            && req.body.is_none()
            && req.layer.is_none()
        {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "至少需要提供 title、description、body 或 layer 之一",
            ));
        }

        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "memory write lock poisoned"))?;

        let entry = self.lookup_entry_by_id_or_short(&req.id)?.ok_or_else(|| {
            CoreError::new(ErrorCode::NotFound, format!("未找到记忆条目 `{}`", req.id))
        })?;
        if !self.is_entry_visible_to_auth(auth, &entry) {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                format!("当前会话范围内不存在记忆条目 `{}`", req.id),
            ));
        }
        if entry.protected && client_opt.is_some() {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                "该记忆条目已开启保护，AI 不可修改或移动；如需调整请由用户在桌面端操作",
            ));
        }

        let (abs_path, disk_bytes, live_rev) = self.read_live_entry_bytes(&entry)?;
        let expected_tok = compute_rev_token(entry.memory_id, &live_rev);
        if req.rev.trim() != expected_tok {
            return Err(CoreError::new(
                ErrorCode::RevisionConflict,
                "rev 版本不匹配（条目已被修改），请先调用 read_memory 读取最新版本再更新",
            ));
        }

        let existing_raw = String::from_utf8(disk_bytes.clone()).map_err(|_| {
            CoreError::new(
                ErrorCode::UnsupportedEncoding,
                "记忆文件不是有效的 UTF-8 文本",
            )
        })?;

        if let Some(ref t) = req.title {
            let clean = normalize_one_line(t);
            if clean.is_empty() {
                return Err(CoreError::new(ErrorCode::InvalidPath, "title 不能为空"));
            }
            if clean.chars().count() > MEMORY_TITLE_MAX_CHARS {
                return Err(CoreError::new(
                    ErrorCode::TooLarge,
                    format!("title 长度不能超过 {MEMORY_TITLE_MAX_CHARS} 字符"),
                ));
            }
        }
        if let Some(ref d) = req.description
            && normalize_one_line(d).chars().count() > MEMORY_DESCRIPTION_MAX_CHARS
        {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!("description 长度不能超过 {MEMORY_DESCRIPTION_MAX_CHARS} 字符"),
            ));
        }
        if let Some(ref b) = req.body
            && b.len() > MEMORY_BODY_MAX_BYTES
        {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!("body 大小不能超过 {MEMORY_BODY_MAX_BYTES} 字节"),
            ));
        }

        let patched = patch_memory_markdown(
            &existing_raw,
            req.title.as_deref(),
            req.description.as_deref(),
            req.body.as_deref(),
        );
        if patched.len() > MEMORY_BODY_MAX_BYTES + 2048 {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                "更新后的记忆文件超过允许大小上限",
            ));
        }
        if let Some(secret_kind) = detect_high_confidence_secret(&patched) {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!("检测到疑似敏感凭据（{secret_kind}），已拒绝写入"),
            ));
        }

        let parsed = extract_memory_header(&patched);
        let new_title = parsed
            .h1_title
            .clone()
            .unwrap_or_else(|| entry.title.clone());
        let new_description = effective_description(&parsed);
        let (author_kind, client_id, client_name) = match client_opt.as_ref() {
            Some(c) => (
                MemoryAuthorKind::AiClient,
                Some(c.client_id),
                Some(c.display_name.as_str()),
            ),
            None => (MemoryAuthorKind::Human, None, None),
        };

        let target_scope = req.layer.unwrap_or(entry.scope);
        let resp = if target_scope != entry.scope {
            let (target_vault, target_project_name) = match target_scope {
                MemoryScope::Global => {
                    let gv = self.ensure_global_vault()?;
                    (self.state_db.get_vault(gv.vault_id)?, None)
                }
                MemoryScope::Project => {
                    let Some(proj) = auth.session_project().and_then(|s| s.project()) else {
                        return Err(CoreError::new(
                            ErrorCode::InvalidPath,
                            "project_unresolved: 当前会话未定位到项目，无法移动至项目记忆",
                        ));
                    };
                    (
                        self.state_db.get_vault(proj.project_memory_vault_id)?,
                        Some(proj.name.clone()),
                    )
                }
            };
            let (_, new_rev) = self.perform_move_entry(
                &entry,
                &target_vault,
                target_scope,
                target_project_name.as_deref(),
                patched.as_bytes(),
                &new_title,
                &new_description,
                author_kind,
                client_id,
                client_name,
            )?;
            UpdateMemoryResponse {
                id: entry.short_id,
                layer: target_scope,
                project_name: target_project_name,
                rev: compute_rev_token(entry.memory_id, &new_rev),
                moved: true,
            }
        } else {
            let vault = self.state_db.get_vault(entry.vault_id)?;
            let snap_path = self.save_snapshot_before_modify(
                &vault.root_path,
                entry.memory_id,
                entry.vault_id,
                entry.source_id,
                &live_rev,
                &disk_bytes,
                "ai_update_backup",
            )?;
            let new_rev = self.replace_memory_file_atomic(&abs_path, patched.as_bytes())?;
            let _ = self
                .state_db
                .update_source_revision(entry.source_id, &new_rev);
            self.state_db.update_memory_entry_content(
                entry.memory_id,
                &new_title,
                &new_description,
                author_kind,
                client_id,
                &new_rev,
            )?;
            self.index_single_path(entry.vault_id, &entry.relative_path);

            let actor_label = client_name.unwrap_or("你");
            let scope_label = self.scope_display_label(entry.scope, entry.project_name.as_deref());
            let summary_zh = format!("{actor_label} 更新了 {scope_label} 的〈{new_title}〉");
            let _ = self.state_db.insert_memory_activity(InsertActivityParams {
                memory_id: entry.memory_id,
                short_id: &entry.short_id,
                title: &new_title,
                action: MemoryActivityAction::Update,
                actor_kind: author_kind,
                client_id,
                client_name,
                from_vault_id: Some(entry.vault_id),
                to_vault_id: Some(entry.vault_id),
                from_scope: Some(entry.scope),
                to_scope: Some(entry.scope),
                from_project_name: entry.project_name.as_deref(),
                to_project_name: entry.project_name.as_deref(),
                from_relative_path: Some(&entry.relative_path),
                to_relative_path: Some(&entry.relative_path),
                before_snapshot_path: Some(&snap_path),
                after_revision: Some(&new_rev),
                summary_zh: &summary_zh,
            });

            UpdateMemoryResponse {
                id: entry.short_id,
                layer: entry.scope,
                project_name: entry.project_name,
                rev: compute_rev_token(entry.memory_id, &new_rev),
                moved: false,
            }
        };

        if let (Some(client), Some(op_id)) = (
            client_opt.as_ref(),
            req.op_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) && let Ok(json) = serde_json::to_string(&resp)
        {
            let _ = self
                .state_db
                .record_op_receipt(client.client_id, op_id, &json);
        }

        Ok(resp)
    }

    fn forget_memory(
        &self,
        auth: &AuthContext,
        req: &ForgetMemoryRequest,
    ) -> Result<ForgetMemoryResponse, CoreError> {
        let client_opt = self.enforce_ai_access(auth)?;
        self.touch_client_if_ai(auth);

        if let (Some(client), Some(op_id)) = (
            client_opt.as_ref(),
            req.op_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) && let Some(cached_json) = self.state_db.lookup_op_receipt(client.client_id, op_id)?
            && let Ok(cached) = serde_json::from_str::<ForgetMemoryResponse>(&cached_json)
        {
            return Ok(cached);
        }

        if let Some(ref client) = client_opt {
            self.check_rate_limit(client.client_id)?;
        }

        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "memory write lock poisoned"))?;

        let entry = self.lookup_entry_by_id_or_short(&req.id)?.ok_or_else(|| {
            CoreError::new(ErrorCode::NotFound, format!("未找到记忆条目 `{}`", req.id))
        })?;
        if !self.is_entry_visible_to_auth(auth, &entry) {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                format!("当前会话范围内不存在记忆条目 `{}`", req.id),
            ));
        }
        if entry.protected && client_opt.is_some() {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                "该记忆条目已开启保护，AI 不可遗忘删除",
            ));
        }

        let (_, _, live_rev) = self.read_live_entry_bytes(&entry)?;
        let expected_tok = compute_rev_token(entry.memory_id, &live_rev);
        if req.rev.trim() != expected_tok {
            return Err(CoreError::new(
                ErrorCode::RevisionConflict,
                "rev 版本不匹配，请先调用 read_memory 确认最新正文后再遗忘",
            ));
        }

        let (author_kind, client_id, client_name) = match client_opt.as_ref() {
            Some(c) => (
                MemoryAuthorKind::AiClient,
                Some(c.client_id),
                Some(c.display_name.as_str()),
            ),
            None => (MemoryAuthorKind::Human, None, None),
        };
        let _ = self.perform_trash_entry(&entry, author_kind, client_id, client_name)?;

        let resp = ForgetMemoryResponse {
            id: entry.short_id,
            layer: entry.scope,
            title: entry.title,
            trashed: true,
        };

        if let (Some(client), Some(op_id)) = (
            client_opt.as_ref(),
            req.op_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) && let Ok(json) = serde_json::to_string(&resp)
        {
            let _ = self
                .state_db
                .record_op_receipt(client.client_id, op_id, &json);
        }

        Ok(resp)
    }

    // ── Human Memory Workspace Management (DesktopAdmin only) ────────────────

    fn get_memory_entry(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<Option<MemoryEntryDetail>, CoreError> {
        let _ = self.sync_vault_entries_from_disk(vault_id);
        let Some(entry) = self.state_db.get_memory_entry_by_source(source_id)? else {
            return Ok(None);
        };
        if entry.vault_id != vault_id {
            return Ok(None);
        }
        Ok(Some(self.get_memory_entry_by_id(entry.memory_id)?))
    }

    fn get_memory_entry_by_id(&self, memory_id: MemoryId) -> Result<MemoryEntryDetail, CoreError> {
        let entry = self
            .state_db
            .get_memory_entry_by_id(memory_id)?
            .ok_or_else(|| {
                CoreError::new(
                    ErrorCode::NotFound,
                    format!("memory entry {memory_id} not found"),
                )
            })?;
        let vault = self.state_db.get_vault(entry.vault_id)?;
        let raw_text = if entry.status == MemoryStatus::Trashed {
            let trash_path = Self::trash_file_path(&vault.root_path, entry.memory_id);
            std::fs::read_to_string(&trash_path).unwrap_or_default()
        } else {
            self.read_live_entry_bytes(&entry)
                .ok()
                .and_then(|(_, bytes, _)| String::from_utf8(bytes).ok())
                .unwrap_or_default()
        };
        let secret_warning = detect_high_confidence_secret(&raw_text).map(|kind| {
            format!("检测到疑似凭据（{kind}），该条目当前已被阻止向外部 AI 暴露，请手动清理")
        });
        let snapshots = self.state_db.list_memory_snapshots(memory_id)?;
        Ok(MemoryEntryDetail {
            entry,
            body_md: raw_text,
            snapshots,
            secret_warning,
        })
    }

    fn list_memory_entries(
        &self,
        req: &ListMemoryEntriesRequest,
    ) -> Result<Vec<MemoryEntrySummary>, CoreError> {
        if let Some(vid) = req.vault_id {
            let _ = self.sync_vault_entries_from_disk(vid);
        } else if !req.only_trashed {
            if let Ok(Some(gv)) = self.find_active_global_vault() {
                let _ = self.sync_vault_entries_from_disk(gv.vault_id);
            }
            if let Ok(projects) = self.state_db.list_projects() {
                for p in projects {
                    let _ = self.sync_vault_entries_from_disk(p.project_memory_vault_id);
                }
            }
        }

        let mut list = match req.vault_id {
            Some(vid) => self.state_db.list_memory_entries_for_vault(
                vid,
                req.include_trashed,
                req.only_trashed,
            )?,
            None => self.state_db.list_all_memory_entries(
                req.scope,
                req.include_trashed,
                req.only_trashed,
            )?,
        };

        if let Some(q) = req
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let ql = q.to_ascii_lowercase();
            list.retain(|e| {
                e.title.to_ascii_lowercase().contains(&ql)
                    || e.description.to_ascii_lowercase().contains(&ql)
                    || e.short_id.to_ascii_lowercase().contains(&ql)
            });
        }

        if let Some(limit) = req.limit {
            list.truncate(limit.clamp(1, 500));
        }
        Ok(list)
    }

    fn set_memory_protected(
        &self,
        req: &SetMemoryProtectedRequest,
    ) -> Result<MemoryEntrySummary, CoreError> {
        self.state_db
            .set_memory_entry_protected(req.memory_id, req.protected)
    }

    fn move_memory(&self, req: &MoveMemoryRequest) -> Result<MoveMemoryResponse, CoreError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "memory write lock poisoned"))?;

        let entry = self
            .state_db
            .get_memory_entry_by_id(req.memory_id)?
            .ok_or_else(|| {
                CoreError::new(
                    ErrorCode::NotFound,
                    format!("memory entry {} not found", req.memory_id),
                )
            })?;
        if entry.status != MemoryStatus::Active {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "回收站内的条目需先恢复后才能移动",
            ));
        }

        let (target_vault, target_project_name) = match req.target_scope {
            MemoryScope::Global => {
                let gv = self.ensure_global_vault()?;
                (self.state_db.get_vault(gv.vault_id)?, None)
            }
            MemoryScope::Project => {
                let pid = req.target_project_id.ok_or_else(|| {
                    CoreError::new(ErrorCode::InvalidPath, "移动至项目记忆时必须指定目标项目")
                })?;
                let proj = self.state_db.get_project(pid)?;
                (
                    self.state_db.get_vault(proj.project_memory_vault_id)?,
                    Some(proj.name),
                )
            }
        };

        if target_vault.vault_id == entry.vault_id {
            return Ok(MoveMemoryResponse { entry });
        }

        let (_, bytes, _) = self.read_live_entry_bytes(&entry)?;
        let (moved, _) = self.perform_move_entry(
            &entry,
            &target_vault,
            req.target_scope,
            target_project_name.as_deref(),
            &bytes,
            &entry.title,
            &entry.description,
            MemoryAuthorKind::Human,
            None,
            None,
        )?;
        Ok(MoveMemoryResponse { entry: moved })
    }

    fn trash_memory(&self, memory_id: MemoryId) -> Result<MemoryEntrySummary, CoreError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "memory write lock poisoned"))?;
        let entry = self
            .state_db
            .get_memory_entry_by_id(memory_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "记忆条目不存在"))?;
        if entry.status == MemoryStatus::Trashed {
            return Ok(entry);
        }
        self.perform_trash_entry(&entry, MemoryAuthorKind::Human, None, None)
    }

    fn restore_memory(&self, memory_id: MemoryId) -> Result<MemoryEntrySummary, CoreError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "memory write lock poisoned"))?;
        let entry = self
            .state_db
            .get_memory_entry_by_id(memory_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "记忆条目不存在"))?;
        if entry.status == MemoryStatus::Active {
            return Ok(entry);
        }

        let vault = self.state_db.get_vault(entry.vault_id)?;
        let trash_path = Self::trash_file_path(&vault.root_path, entry.memory_id);
        let bytes = std::fs::read(&trash_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法读取回收站中的记忆文件：{err}"),
            )
        })?;

        let (rel, abs) = match resolve_within_vault(&vault.root_path, &entry.relative_path, false) {
            Ok(p) if !p.exists() => (entry.relative_path.clone(), p),
            _ => self.allocate_unique_slug_path(&vault.root_path, &entry.title)?,
        };
        let rev = self.replace_memory_file_atomic(&abs, &bytes)?;
        let _ = std::fs::remove_file(&trash_path);

        let identity =
            self.state_db
                .get_or_create_source_identity(entry.vault_id, &rel, Some(&rev))?;
        let restored =
            self.state_db
                .mark_memory_restored(entry.memory_id, identity.source_id, &rel, &rev)?;
        self.index_single_path(entry.vault_id, &rel);

        let scope_label = self.scope_display_label(entry.scope, entry.project_name.as_deref());
        let summary_zh = format!("你从回收站恢复了 {scope_label} 的〈{}〉", entry.title);
        let _ = self.state_db.insert_memory_activity(InsertActivityParams {
            memory_id: entry.memory_id,
            short_id: &entry.short_id,
            title: &entry.title,
            action: MemoryActivityAction::Restore,
            actor_kind: MemoryAuthorKind::Human,
            client_id: None,
            client_name: None,
            from_vault_id: Some(entry.vault_id),
            to_vault_id: Some(entry.vault_id),
            from_scope: Some(entry.scope),
            to_scope: Some(entry.scope),
            from_project_name: entry.project_name.as_deref(),
            to_project_name: entry.project_name.as_deref(),
            from_relative_path: Some(&rel),
            to_relative_path: Some(&rel),
            before_snapshot_path: None,
            after_revision: Some(&rev),
            summary_zh: &summary_zh,
        });

        Ok(restored)
    }

    fn purge_memory(&self, memory_id: MemoryId) -> Result<(), CoreError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "memory write lock poisoned"))?;
        let entry = self
            .state_db
            .get_memory_entry_by_id(memory_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "记忆条目不存在"))?;
        let vault = self.state_db.get_vault(entry.vault_id)?;
        let trash_path = Self::trash_file_path(&vault.root_path, entry.memory_id);
        let _ = std::fs::remove_file(&trash_path);
        if entry.status == MemoryStatus::Active
            && let Ok(abs) = resolve_within_vault(&vault.root_path, &entry.relative_path, true)
        {
            let _ = std::fs::remove_file(&abs);
            let _ = self
                .state_db
                .mark_source_deleted_by_path(entry.vault_id, &entry.relative_path);
            self.index_single_path(entry.vault_id, &entry.relative_path);
        }
        let snap_paths = self.state_db.purge_memory_entry(memory_id)?;
        for p in snap_paths {
            let _ = std::fs::remove_file(p);
        }
        Ok(())
    }

    fn rollback_memory(
        &self,
        req: &RollbackMemoryRequest,
    ) -> Result<RollbackMemoryResponse, CoreError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "memory write lock poisoned"))?;
        let entry = self
            .state_db
            .get_memory_entry_by_id(req.memory_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "记忆条目不存在"))?;
        let (snap_summary, snap_path) = self
            .state_db
            .get_memory_snapshot(req.snapshot_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "快照不存在"))?;
        if snap_summary.memory_id != entry.memory_id {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "快照不属于指定记忆条目",
            ));
        }

        let snap_bytes = std::fs::read(&snap_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法读取快照文件：{err}"),
            )
        })?;
        let vault = self.state_db.get_vault(entry.vault_id)?;
        if let Ok((_, cur_bytes, cur_rev)) = self.read_live_entry_bytes(&entry) {
            let _ = self.save_snapshot_before_modify(
                &vault.root_path,
                entry.memory_id,
                entry.vault_id,
                entry.source_id,
                &cur_rev,
                &cur_bytes,
                "pre_rollback_backup",
            );
        }

        let abs = resolve_within_vault(&vault.root_path, &entry.relative_path, false)?;
        let new_rev = self.replace_memory_file_atomic(&abs, &snap_bytes)?;
        let _ = self
            .state_db
            .update_source_revision(entry.source_id, &new_rev);

        let text = String::from_utf8_lossy(&snap_bytes);
        let header = extract_memory_header(&text);
        let title = header
            .h1_title
            .clone()
            .unwrap_or_else(|| entry.title.clone());
        let description = effective_description(&header);
        self.state_db.update_memory_entry_content(
            entry.memory_id,
            &title,
            &description,
            MemoryAuthorKind::Human,
            None,
            &new_rev,
        )?;
        self.index_single_path(entry.vault_id, &entry.relative_path);

        Ok(RollbackMemoryResponse {
            memory_id: entry.memory_id,
            source_id: entry.source_id,
            new_revision: new_rev,
            restored_from_snapshot_id: req.snapshot_id,
        })
    }

    fn list_memory_activities(
        &self,
        client_id: Option<ClientId>,
        limit: usize,
    ) -> Result<Vec<MemoryActivityEntry>, CoreError> {
        let rows = self.state_db.list_memory_activities(client_id, limit)?;
        let mut out = Vec::with_capacity(rows.len());
        for mut row in rows {
            if row.entry.can_undo {
                row.entry.can_undo = self.verify_activity_still_undoable(&row).is_ok();
            }
            out.push(row.entry);
        }
        Ok(out)
    }

    fn undo_memory_activity(
        &self,
        activity_id: ActivityId,
    ) -> Result<UndoMemoryActivityResponse, CoreError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "memory write lock poisoned"))?;
        let row = self
            .state_db
            .get_memory_activity(activity_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "活动记录不存在"))?;
        let current = self.verify_activity_still_undoable(&row)?;

        let (restored_vault_id, restored_path, restored_revision, summary_zh) =
            match row.entry.action {
                MemoryActivityAction::Remember => {
                    // Undo a newly created entry by moving it to trash.
                    let vault = self.state_db.get_vault(current.vault_id)?;
                    let (abs, bytes, _) = self.read_live_entry_bytes(&current)?;
                    let trash_path = Self::trash_file_path(&vault.root_path, current.memory_id);
                    if let Some(parent) = trash_path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    write_and_sync(&trash_path, &bytes)?;
                    let _ = std::fs::remove_file(&abs);
                    let _ = self
                        .state_db
                        .mark_source_deleted_by_path(current.vault_id, &current.relative_path);
                    let _ = self.state_db.mark_memory_trashed(
                        current.memory_id,
                        MemoryAuthorKind::Human,
                        None,
                    )?;
                    self.index_single_path(current.vault_id, &current.relative_path);
                    (
                        current.vault_id,
                        current.relative_path.clone(),
                        None,
                        format!("已撤销新增〈{}〉并移入回收站", current.title),
                    )
                }
                MemoryActivityAction::Update | MemoryActivityAction::HumanEdit => {
                    let snap_path = row.before_snapshot_path.as_deref().ok_or_else(|| {
                        CoreError::new(ErrorCode::SourceUnreadable, "缺少操作前快照，无法撤销")
                    })?;
                    let before_bytes = std::fs::read(snap_path).map_err(|err| {
                        CoreError::new(
                            ErrorCode::SourceUnreadable,
                            format!("无法读取操作前快照：{err}"),
                        )
                    })?;
                    let vault = self.state_db.get_vault(current.vault_id)?;
                    let abs =
                        resolve_within_vault(&vault.root_path, &current.relative_path, false)?;
                    let new_rev = self.replace_memory_file_atomic(&abs, &before_bytes)?;
                    let _ = self
                        .state_db
                        .update_source_revision(current.source_id, &new_rev);
                    let text = String::from_utf8_lossy(&before_bytes);
                    let header = extract_memory_header(&text);
                    let title = header
                        .h1_title
                        .clone()
                        .unwrap_or_else(|| current.title.clone());
                    let desc = effective_description(&header);
                    self.state_db.update_memory_entry_content(
                        current.memory_id,
                        &title,
                        &desc,
                        MemoryAuthorKind::Human,
                        None,
                        &new_rev,
                    )?;
                    self.index_single_path(current.vault_id, &current.relative_path);
                    (
                        current.vault_id,
                        current.relative_path.clone(),
                        Some(new_rev),
                        format!("已撤销对〈{title}〉的修改"),
                    )
                }
                MemoryActivityAction::Forget => {
                    let vault = self.state_db.get_vault(current.vault_id)?;
                    let trash_path = Self::trash_file_path(&vault.root_path, current.memory_id);
                    let bytes = std::fs::read(&trash_path)
                        .or_else(|_| {
                            row.before_snapshot_path
                                .as_deref()
                                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
                                .and_then(std::fs::read)
                        })
                        .map_err(|err| {
                            CoreError::new(
                                ErrorCode::SourceUnreadable,
                                format!("无法读取已删除条目的备份：{err}"),
                            )
                        })?;
                    let target_rel = row
                        .from_relative_path
                        .as_deref()
                        .unwrap_or(&current.relative_path);
                    let (rel, abs) = match resolve_within_vault(&vault.root_path, target_rel, false)
                    {
                        Ok(p) if !p.exists() => (target_rel.to_string(), p),
                        _ => self.allocate_unique_slug_path(&vault.root_path, &current.title)?,
                    };
                    let new_rev = self.replace_memory_file_atomic(&abs, &bytes)?;
                    let _ = std::fs::remove_file(&trash_path);
                    let identity = self.state_db.get_or_create_source_identity(
                        current.vault_id,
                        &rel,
                        Some(&new_rev),
                    )?;
                    self.state_db.mark_memory_restored(
                        current.memory_id,
                        identity.source_id,
                        &rel,
                        &new_rev,
                    )?;
                    self.index_single_path(current.vault_id, &rel);
                    (
                        current.vault_id,
                        rel,
                        Some(new_rev),
                        format!("已撤销删除，恢复〈{}〉", current.title),
                    )
                }
                MemoryActivityAction::Move => {
                    let from_vault_id = row.from_vault_id.ok_or_else(|| {
                        CoreError::new(ErrorCode::Internal, "活动记录缺少源分区信息")
                    })?;
                    let from_vault = self.state_db.get_vault(from_vault_id)?;
                    let to_vault = self.state_db.get_vault(current.vault_id)?;
                    let before_bytes = match row.before_snapshot_path.as_deref() {
                        Some(p) => std::fs::read(p).ok(),
                        None => None,
                    };
                    let bytes = match before_bytes {
                        Some(b) => b,
                        None => self.read_live_entry_bytes(&current)?.1,
                    };
                    let target_rel = row
                        .from_relative_path
                        .as_deref()
                        .unwrap_or(&current.relative_path);
                    let (rel, abs) =
                        match resolve_within_vault(&from_vault.root_path, target_rel, false) {
                            Ok(p) if !p.exists() => (target_rel.to_string(), p),
                            _ => self
                                .allocate_unique_slug_path(&from_vault.root_path, &current.title)?,
                        };
                    let new_rev = self.replace_memory_file_atomic(&abs, &bytes)?;
                    if let Ok(old_to_abs) =
                        resolve_within_vault(&to_vault.root_path, &current.relative_path, true)
                    {
                        let _ = std::fs::remove_file(&old_to_abs);
                    }
                    let _ = self
                        .state_db
                        .mark_source_deleted_by_path(current.vault_id, &current.relative_path);

                    let new_identity = self.state_db.get_or_create_source_identity(
                        from_vault_id,
                        &rel,
                        Some(&new_rev),
                    )?;
                    let text = String::from_utf8_lossy(&bytes);
                    let header = extract_memory_header(&text);
                    let title = header
                        .h1_title
                        .clone()
                        .unwrap_or_else(|| current.title.clone());
                    let desc = effective_description(&header);
                    self.state_db.move_memory_entry(
                        current.memory_id,
                        from_vault_id,
                        new_identity.source_id,
                        &rel,
                        &title,
                        &desc,
                        MemoryAuthorKind::Human,
                        None,
                        &new_rev,
                    )?;
                    self.index_single_path(current.vault_id, &current.relative_path);
                    self.index_single_path(from_vault_id, &rel);
                    (
                        from_vault_id,
                        rel,
                        Some(new_rev),
                        format!("已撤销移动，将〈{title}〉移回原分区"),
                    )
                }
                MemoryActivityAction::Restore | MemoryActivityAction::Undo => {
                    return Err(CoreError::new(ErrorCode::InvalidPath, "不支持撤销此操作"));
                }
            };

        self.state_db.mark_memory_activity_undone(activity_id)?;
        let _ = self.state_db.insert_memory_activity(InsertActivityParams {
            memory_id: current.memory_id,
            short_id: &current.short_id,
            title: &current.title,
            action: MemoryActivityAction::Undo,
            actor_kind: MemoryAuthorKind::Human,
            client_id: None,
            client_name: None,
            from_vault_id: Some(current.vault_id),
            to_vault_id: Some(restored_vault_id),
            from_scope: Some(current.scope),
            to_scope: row.entry.from_scope.or(Some(current.scope)),
            from_project_name: current.project_name.as_deref(),
            to_project_name: row.entry.from_project_name.as_deref(),
            from_relative_path: Some(&current.relative_path),
            to_relative_path: Some(&restored_path),
            before_snapshot_path: None,
            after_revision: restored_revision.as_ref(),
            summary_zh: &summary_zh,
        });

        Ok(UndoMemoryActivityResponse {
            activity_id,
            memory_id: current.memory_id,
            short_id: current.short_id,
            restored_vault_id,
            restored_path,
            restored_revision,
            summary_zh,
        })
    }
}

// ── Git Repository & Path Helpers ────────────────────────────────────────────

fn path_is_within_root(candidate_key: &str, root_key: &str) -> bool {
    if candidate_key == root_key {
        return true;
    }
    candidate_key
        .strip_prefix(root_key)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Walks upward from `start` while staying inside `allowed_roots` looking for `.git`.
/// Returns `(repo_worktree_root, canonical_git_common_dir)`.
fn find_git_repo_within_roots(
    start: &Path,
    allowed_roots: &[PathBuf],
) -> (Option<PathBuf>, Option<PathBuf>) {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        let dir_key = normalize_win_path_key(&dir.to_string_lossy());
        let within = allowed_roots.iter().any(|r| {
            let rk = normalize_win_path_key(&r.to_string_lossy());
            path_is_within_root(&dir_key, &rk)
        });
        if !within {
            break;
        }
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            let common = canonicalize_vault_root(&dot_git).unwrap_or(dot_git);
            return (Some(dir.to_path_buf()), Some(common));
        }
        if dot_git.is_file()
            && let Some(common) = resolve_git_common_dir_from_file(dir, &dot_git)
        {
            return (Some(dir.to_path_buf()), Some(common));
        }
        cur = dir.parent();
    }
    (None, None)
}

/// Parses a Git worktree `.git` file (`gitdir: <path>`) and follows `commondir` if present
/// so verified worktrees of the same main repository safely share one project memory partition.
fn resolve_git_common_dir_from_file(worktree_root: &Path, dot_git_file: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dot_git_file).ok()?;
    let gitdir_line = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))?;
    let raw_gitdir = Path::new(gitdir_line.trim());
    let gitdir = if raw_gitdir.is_absolute() {
        raw_gitdir.to_path_buf()
    } else {
        worktree_root.join(raw_gitdir)
    };
    let canon_gitdir = canonicalize_vault_root(&gitdir).ok()?;
    let commondir_file = canon_gitdir.join("commondir");
    if commondir_file.is_file()
        && let Ok(rel) = std::fs::read_to_string(&commondir_file)
    {
        let rel_trimmed = rel.trim();
        if !rel_trimmed.is_empty() {
            let candidate = Path::new(rel_trimmed);
            let joined = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                canon_gitdir.join(candidate)
            };
            if let Ok(canon_common) = canonicalize_vault_root(&joined) {
                return Some(canon_common);
            }
        }
    }
    Some(canon_gitdir)
}

fn write_and_sync(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let mut file = std::fs::File::create(path).map_err(|err| {
        CoreError::new(
            ErrorCode::PermissionDenied,
            format!("failed to create file `{}`: {err}", path.display()),
        )
    })?;
    file.write_all(bytes).map_err(|err| {
        CoreError::new(
            ErrorCode::Internal,
            format!("failed to write file `{}`: {err}", path.display()),
        )
    })?;
    file.sync_all().map_err(|err| {
        CoreError::new(
            ErrorCode::Internal,
            format!("failed to sync file `{}`: {err}", path.display()),
        )
    })?;
    Ok(())
}

fn parse_offset_cursor(cursor: Option<&str>) -> usize {
    cursor
        .and_then(|c| c.trim().strip_prefix("off:"))
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(0)
}

fn estimate_index_item_bytes(item: &ListMemoriesItem) -> usize {
    item.id.len() + item.title.len() + item.description.len() + 48
}

fn fit_items_in_budget(
    items: Vec<ListMemoriesItem>,
    budget: usize,
) -> (Vec<ListMemoriesItem>, usize) {
    let total = items.len();
    let mut out = Vec::new();
    let mut used = 0usize;
    for item in items {
        let cost = estimate_index_item_bytes(&item);
        if used + cost > budget && !out.is_empty() {
            break;
        }
        used += cost;
        out.push(item);
    }
    let omitted = total.saturating_sub(out.len());
    (out, omitted)
}

fn extract_short_excerpt(raw: &str, query: &str) -> String {
    let body = extract_memory_body(raw);
    let ql = query.to_ascii_lowercase();
    for line in body.lines() {
        let t = line.trim();
        if !t.is_empty() && t.to_ascii_lowercase().contains(&ql) {
            return weftleaf_core::truncate_chars(&normalize_one_line(t), 180);
        }
    }
    weftleaf_core::truncate_chars(&normalize_one_line(&body), 180)
}

fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

fn simple_terms(text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    for token in text.split(|c: char| !c.is_alphanumeric()) {
        let t = token.trim().to_ascii_lowercase();
        if t.chars().count() >= 2 {
            out.insert(t);
        }
    }
    out
}

fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use weftleaf_core::{AiClientPreset, CreateVaultRequest};

    struct TestEnv {
        _tmp: tempfile::TempDir,
        code_root: PathBuf,
        storage: Arc<LocalVaultStorage>,
        memory: LocalMemoryService,
    }

    fn setup_env() -> TestEnv {
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().join("profile");
        let mem_root = tmp.path().join("Memory");
        let code_root = tmp.path().join("code");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::create_dir_all(&code_root).unwrap();

        let storage = Arc::new(
            LocalVaultStorage::open_with_default_memory_root(
                &profile.join("state.sqlite"),
                profile.join("config.toml"),
                mem_root,
            )
            .unwrap(),
        );
        let index = Arc::new(
            LocalVaultIndex::open(storage.state_db(), &profile.join("index.sqlite")).unwrap(),
        );
        let memory = LocalMemoryService::new(Arc::clone(&storage), Some(index));
        memory
            .configure_memory_storage(&ConfigureMemoryStorageRequest {
                root_dir: None,
                memory_enabled: Some(true),
                allowed_project_roots: Some(vec![code_root.to_string_lossy().into_owned()]),
            })
            .unwrap();
        TestEnv {
            _tmp: tmp,
            code_root,
            storage,
            memory,
        }
    }

    fn make_git_repo(dir: &Path) {
        std::fs::create_dir_all(dir.join(".git")).unwrap();
    }

    #[test]
    fn cross_client_shared_memory_and_project_isolation_work_end_to_end() {
        let env = setup_env();
        let repo_a = env.code_root.join("alpha");
        let repo_b = env.code_root.join("beta");
        make_git_repo(&repo_a);
        make_git_repo(&repo_b);

        let codex = env
            .memory
            .create_ai_client(&CreateAiClientRequest {
                preset: AiClientPreset::Codex,
                display_name: Some("Codex".into()),
                slug: None,
            })
            .unwrap();
        let claude = env
            .memory
            .create_ai_client(&CreateAiClientRequest {
                preset: AiClientPreset::ClaudeCode,
                display_name: Some("Claude Code".into()),
                slug: None,
            })
            .unwrap();

        let codex_auth_raw = env
            .memory
            .authenticate_client(&codex.client.slug, &codex.raw_token)
            .unwrap();
        let claude_auth_raw = env
            .memory
            .authenticate_client(&claude.client.slug, &claude.raw_token)
            .unwrap();

        let ctx_a = env
            .memory
            .resolve_session_project(
                &AuthContext::AiClient {
                    client: codex_auth_raw.clone(),
                    session_project: SessionProjectContext::GlobalOnly {
                        reason: String::new(),
                    },
                },
                &ResolveSessionProjectRequest {
                    roots: vec![repo_a.to_string_lossy().into_owned()],
                    cwd: None,
                    explicit_project_root: None,
                },
            )
            .unwrap();
        assert_eq!(ctx_a.project().unwrap().name, "alpha");

        let codex_in_a = AuthContext::AiClient {
            client: codex_auth_raw,
            session_project: ctx_a.clone(),
        };

        // Codex writes a project memory in alpha AND a global preference.
        let proj_mem = env
            .memory
            .remember(
                &codex_in_a,
                &RememberRequest {
                    title: "Windows IME 回车处理".into(),
                    description: "组合态期间回车先确认候选".into(),
                    body: "在 GPUI 输入框中需要检测 IME composing 状态。".into(),
                    layer: None,
                    op_id: Some("op-1".into()),
                },
            )
            .unwrap();
        assert_eq!(proj_mem.layer, MemoryScope::Project);

        // Idempotent replay returns same ID without duplicating.
        let replay = env
            .memory
            .remember(
                &codex_in_a,
                &RememberRequest {
                    title: "Windows IME 回车处理".into(),
                    description: "组合态期间回车先确认候选".into(),
                    body: "在 GPUI 输入框中需要检测 IME composing 状态。".into(),
                    layer: None,
                    op_id: Some("op-1".into()),
                },
            )
            .unwrap();
        assert_eq!(replay.id, proj_mem.id);

        let glob_mem = env
            .memory
            .remember(
                &codex_in_a,
                &RememberRequest {
                    title: "提交说明语言".into(),
                    description: "所有仓库统一使用中文提交说明".into(),
                    body: "提交 commit message 时默认使用简洁中文。".into(),
                    layer: Some(MemoryScope::Global),
                    op_id: None,
                },
            )
            .unwrap();
        assert_eq!(glob_mem.layer, MemoryScope::Global);

        // Claude Code in alpha immediately sees BOTH project and global memories!
        let claude_in_a = AuthContext::AiClient {
            client: claude_auth_raw.clone(),
            session_project: ctx_a,
        };
        let listed_a = env
            .memory
            .list_memories(&claude_in_a, &ListMemoriesRequest::default())
            .unwrap();
        assert_eq!(listed_a.project_total, 1);
        assert_eq!(listed_a.global_total, 1);

        // Claude Code in beta sees global memory, NOT alpha's project memory!
        let ctx_b = env
            .memory
            .resolve_session_project(
                &AuthContext::AiClient {
                    client: claude_auth_raw.clone(),
                    session_project: SessionProjectContext::GlobalOnly {
                        reason: String::new(),
                    },
                },
                &ResolveSessionProjectRequest {
                    roots: vec![repo_b.to_string_lossy().into_owned()],
                    cwd: None,
                    explicit_project_root: None,
                },
            )
            .unwrap();
        let claude_in_b = AuthContext::AiClient {
            client: claude_auth_raw,
            session_project: ctx_b,
        };
        let listed_b = env
            .memory
            .list_memories(&claude_in_b, &ListMemoriesRequest::default())
            .unwrap();
        assert_eq!(listed_b.project_total, 0);
        assert_eq!(listed_b.global_total, 1);
        assert!(
            env.memory
                .read_memory(
                    &claude_in_b,
                    &ReadMemoryRequest {
                        id: proj_mem.id.clone(),
                        max_output_bytes: None,
                    }
                )
                .is_err()
        );
    }

    #[test]
    fn worktrees_share_project_memory_and_same_basename_clones_stay_isolated() {
        let env = setup_env();
        let main_repo = env.code_root.join("group-a").join("app");
        let worktree = env.code_root.join("worktrees").join("app-feat");
        let other_clone = env.code_root.join("group-b").join("app");
        make_git_repo(&main_repo);
        let wt_gitdir = main_repo.join(".git").join("worktrees").join("app-feat");
        std::fs::create_dir_all(&wt_gitdir).unwrap();
        std::fs::write(wt_gitdir.join("commondir"), "../..\n").unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .unwrap();
        make_git_repo(&other_clone);

        let admin = AuthContext::DesktopAdmin;
        let ctx_main = env
            .memory
            .resolve_session_project(
                &admin,
                &ResolveSessionProjectRequest {
                    roots: vec![main_repo.to_string_lossy().into_owned()],
                    cwd: None,
                    explicit_project_root: None,
                },
            )
            .unwrap();
        let ctx_wt = env
            .memory
            .resolve_session_project(
                &admin,
                &ResolveSessionProjectRequest {
                    roots: vec![worktree.to_string_lossy().into_owned()],
                    cwd: None,
                    explicit_project_root: None,
                },
            )
            .unwrap();
        let ctx_other = env
            .memory
            .resolve_session_project(
                &admin,
                &ResolveSessionProjectRequest {
                    roots: vec![other_clone.to_string_lossy().into_owned()],
                    cwd: None,
                    explicit_project_root: None,
                },
            )
            .unwrap();

        assert_eq!(
            ctx_main.project().unwrap().project_id,
            ctx_wt.project().unwrap().project_id
        );
        assert_ne!(
            ctx_main.project().unwrap().project_id,
            ctx_other.project().unwrap().project_id
        );
    }

    #[test]
    fn protection_rev_conflict_move_trash_undo_and_secret_blocking_work() {
        let env = setup_env();
        let repo = env.code_root.join("weftleaf");
        make_git_repo(&repo);
        // Also create an active personal Notes vault to guarantee zero leakage.
        let notes_dir = env._tmp.path().join("notes");
        std::fs::create_dir_all(&notes_dir).unwrap();
        let _notes = env
            .storage
            .create_vault(&CreateVaultRequest {
                parent_dir: notes_dir.to_string_lossy().into_owned(),
                name: "personal".into(),
                kind: VaultKind::Notes,
                memory_scope: None,
            })
            .unwrap();

        let client = env
            .memory
            .create_ai_client(&CreateAiClientRequest {
                preset: AiClientPreset::Codex,
                display_name: None,
                slug: None,
            })
            .unwrap();
        let auth_raw = env
            .memory
            .authenticate_client(&client.client.slug, &client.raw_token)
            .unwrap();
        let ctx = env
            .memory
            .resolve_session_project(
                &AuthContext::AiClient {
                    client: auth_raw.clone(),
                    session_project: SessionProjectContext::GlobalOnly {
                        reason: String::new(),
                    },
                },
                &ResolveSessionProjectRequest {
                    roots: vec![repo.to_string_lossy().into_owned()],
                    cwd: None,
                    explicit_project_root: None,
                },
            )
            .unwrap();
        let ai_auth = AuthContext::AiClient {
            client: auth_raw,
            session_project: ctx,
        };

        // Secret rejected at write gate.
        let secret_err = env
            .memory
            .remember(
                &ai_auth,
                &RememberRequest {
                    title: "密钥".into(),
                    description: "token".into(),
                    body: "ghp_1234567890abcdefghijklmnop".into(),
                    layer: None,
                    op_id: None,
                },
            )
            .unwrap_err();
        assert_eq!(secret_err.code, ErrorCode::PermissionDenied);

        // Save normal entry, read rev, move to global via update_memory.
        let created = env
            .memory
            .remember(
                &ai_auth,
                &RememberRequest {
                    title: "代码风格".into(),
                    description: "偏好中文注释".into(),
                    body: "新增模块顶部写简洁中文说明。".into(),
                    layer: Some(MemoryScope::Project),
                    op_id: None,
                },
            )
            .unwrap();

        let moved = env
            .memory
            .update_memory(
                &ai_auth,
                &UpdateMemoryRequest {
                    id: created.id.clone(),
                    rev: created.rev.clone(),
                    title: None,
                    description: None,
                    body: None,
                    layer: Some(MemoryScope::Global),
                    op_id: None,
                },
            )
            .unwrap();
        assert!(moved.moved);
        assert_eq!(moved.layer, MemoryScope::Global);
        assert_eq!(moved.id, created.id);

        // Stale rev rejected.
        let stale = env
            .memory
            .update_memory(
                &ai_auth,
                &UpdateMemoryRequest {
                    id: created.id.clone(),
                    rev: "r_000000000000".into(),
                    title: Some("新标题".into()),
                    description: None,
                    body: None,
                    layer: None,
                    op_id: None,
                },
            )
            .unwrap_err();
        assert_eq!(stale.code, ErrorCode::RevisionConflict);

        // Human enables explicit protection -> AI cannot update or forget.
        let entry_summary = env
            .memory
            .list_memory_entries(&ListMemoryEntriesRequest::default())
            .unwrap()
            .into_iter()
            .find(|e| e.short_id == created.id)
            .unwrap();
        env.memory
            .set_memory_protected(&SetMemoryProtectedRequest {
                memory_id: entry_summary.memory_id,
                protected: true,
            })
            .unwrap();
        let prot_err = env
            .memory
            .forget_memory(
                &ai_auth,
                &ForgetMemoryRequest {
                    id: created.id.clone(),
                    rev: moved.rev.clone(),
                    op_id: None,
                },
            )
            .unwrap_err();
        assert_eq!(prot_err.code, ErrorCode::PermissionDenied);

        // Human undoes the move activity -> entry returns to project layer with same short_id.
        let activities = env.memory.list_memory_activities(None, 10).unwrap();
        let move_act = activities
            .iter()
            .find(|a| a.action == MemoryActivityAction::Move)
            .unwrap();
        assert!(move_act.can_undo);
        env.memory
            .undo_memory_activity(move_act.activity_id)
            .unwrap();

        let after_undo = env
            .memory
            .get_memory_entry_by_id(entry_summary.memory_id)
            .unwrap();
        assert_eq!(after_undo.entry.scope, MemoryScope::Project);
        assert_eq!(after_undo.entry.short_id, created.id);

        // Master switch off immediately blocks AI access.
        env.memory
            .configure_memory_storage(&ConfigureMemoryStorageRequest {
                root_dir: None,
                memory_enabled: Some(false),
                allowed_project_roots: None,
            })
            .unwrap();
        let off_err = env
            .memory
            .list_memories(&ai_auth, &ListMemoriesRequest::default())
            .unwrap_err();
        assert_eq!(off_err.code, ErrorCode::PermissionDenied);
    }

    #[test]
    fn layer_cap_and_global_only_fallback_are_strictly_enforced() {
        let env = setup_env();
        let limited = LocalMemoryService::new(Arc::clone(&env.storage), env.memory.index.clone())
            .with_layer_limit(2);

        let global_only_auth = AuthContext::AiClient {
            client: {
                let c = limited
                    .create_ai_client(&CreateAiClientRequest {
                        preset: AiClientPreset::Cursor,
                        display_name: None,
                        slug: None,
                    })
                    .unwrap();
                limited
                    .authenticate_client(&c.client.slug, &c.raw_token)
                    .unwrap()
            },
            session_project: SessionProjectContext::GlobalOnly {
                reason: "未定位到仓库".into(),
            },
        };

        // Omitting layer in GlobalOnly mode MUST NOT silently write to global.
        let unresolved_err = limited
            .remember(
                &global_only_auth,
                &RememberRequest {
                    title: "局部踩坑".into(),
                    description: "仅本项目".into(),
                    body: "不应静默写入全局".into(),
                    layer: None,
                    op_id: None,
                },
            )
            .unwrap_err();
        assert_eq!(unresolved_err.code, ErrorCode::InvalidPath);

        // Explicit global works up to limit (2), third entry is rejected cleanly.
        for i in 1..=2 {
            limited
                .remember(
                    &global_only_auth,
                    &RememberRequest {
                        title: format!("偏好 {i}"),
                        description: format!("说明 {i}"),
                        body: format!("正文 {i}"),
                        layer: Some(MemoryScope::Global),
                        op_id: None,
                    },
                )
                .unwrap();
        }
        let full_err = limited
            .remember(
                &global_only_auth,
                &RememberRequest {
                    title: "偏好 3".into(),
                    description: "说明 3".into(),
                    body: "正文 3".into(),
                    layer: Some(MemoryScope::Global),
                    op_id: None,
                },
            )
            .unwrap_err();
        assert_eq!(full_err.code, ErrorCode::TooLarge);
    }
}

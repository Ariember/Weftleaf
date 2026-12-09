//! Background local & WebDAV backup coordinator for `weftleafd`.
//!
//! Responsibilities:
//! - Creates standard UTF-8 ZIP64 vault backups to local directory and/or WebDAV.
//! - Runs a lightweight scheduled backup loop honoring per-vault `interval_minutes` and `max_retention`.
//! - Prunes oldest managed backups beyond `max_retention` locally and on WebDAV.
//! - Performs safe restores (`NewVault` or `OverwriteExisting` with mandatory `PreRestore` local safety backup).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::{Mutex as AsyncMutex, Notify, watch};
use tracing::{info, warn};
use weftleaf_core::{
    BackupConfig, BackupLocation, BackupRecord, BackupRestoreMode, BackupTargetKind,
    BackupTriggerKind, ConfigureBackupRequest, CoreError, CreateBackupRequest,
    CreateBackupResponse, DeleteBackupRequest, DeleteBackupResponse, ErrorCode, ListBackupsRequest,
    ListBackupsResponse, RestoreBackupRequest, RestoreBackupResponse, VaultId,
    clamp_backup_interval_minutes, clamp_backup_max_retention, normalize_webdav_remote_path,
    normalize_webdav_url,
};
use weftleaf_protocol::ProfilePaths;
use weftleaf_storage::path_security::path_is_within_root;
use weftleaf_storage::{
    BackupConfigRecord, ExportBackupParams, LocalVaultStorage, build_backup_filename,
    export_vault_backup_zip, restore_backup_as_new_vault, restore_backup_into_existing_vault,
};
use weftleaf_sync::{SyncError, WebDavClient};

use crate::indexer_worker::IndexerCoordinator;

const SCHEDULER_TICK_SECS: u64 = 60;
const MAX_PRE_RESTORE_SAFETY_BACKUPS: usize = 5;

struct ActiveBackupGuard {
    active_jobs: Arc<AtomicU32>,
    activity_notify: Arc<Notify>,
}

impl ActiveBackupGuard {
    fn enter(active_jobs: Arc<AtomicU32>, activity_notify: Arc<Notify>) -> Self {
        active_jobs.fetch_add(1, Ordering::SeqCst);
        activity_notify.notify_waiters();
        Self {
            active_jobs,
            activity_notify,
        }
    }
}

impl Drop for ActiveBackupGuard {
    fn drop(&mut self) {
        self.active_jobs.fetch_sub(1, Ordering::SeqCst);
        self.activity_notify.notify_waiters();
    }
}

pub struct BackupCoordinator {
    storage: Arc<LocalVaultStorage>,
    profile: ProfilePaths,
    indexer: Option<Arc<IndexerCoordinator>>,
    activity_notify: Arc<Notify>,
    active_jobs: Arc<AtomicU32>,
    cancel_flag: Arc<AtomicBool>,
    vault_locks: Arc<Mutex<HashMap<VaultId, Arc<AsyncMutex<()>>>>>,
}

impl BackupCoordinator {
    pub fn start(
        storage: Arc<LocalVaultStorage>,
        profile: ProfilePaths,
        indexer: Option<Arc<IndexerCoordinator>>,
        shutdown_rx: watch::Receiver<bool>,
        activity_notify: Arc<Notify>,
    ) -> Arc<Self> {
        let coord = Arc::new(Self {
            storage,
            profile,
            indexer,
            activity_notify,
            active_jobs: Arc::new(AtomicU32::new(0)),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            vault_locks: Arc::new(Mutex::new(HashMap::new())),
        });

        let sched_coord = Arc::clone(&coord);
        let mut sched_shutdown = shutdown_rx;
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(SCHEDULER_TICK_SECS));
            // Skip immediate first tick at daemon startup so startup stays crisp.
            interval.tick().await;
            loop {
                tokio::select! {
                    changed = sched_shutdown.changed() => {
                        if changed.is_err() || *sched_shutdown.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        sched_coord.run_due_scheduled_backups().await;
                    }
                }
            }
        });

        coord
    }

    pub fn active_jobs(&self) -> u32 {
        self.active_jobs.load(Ordering::SeqCst)
    }

    pub fn cancel_all(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    fn vault_lock(&self, vault_id: VaultId) -> Arc<AsyncMutex<()>> {
        let mut map = self.vault_locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(vault_id)
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    fn effective_local_dir(&self, vault_id: VaultId, configured: &str) -> PathBuf {
        let trimmed = configured.trim();
        if trimmed.is_empty() {
            self.profile.default_vault_backups_dir(vault_id)
        } else {
            PathBuf::from(trimmed)
        }
    }

    pub fn get_config(&self, vault_id: VaultId) -> Result<BackupConfig, CoreError> {
        // Ensure vault exists.
        let _ = self.storage.state_db().get_vault(vault_id)?;
        let default_dir = self
            .profile
            .default_vault_backups_dir(vault_id)
            .to_string_lossy()
            .into_owned();
        let Some(rec) = self.storage.state_db().get_backup_config(vault_id)? else {
            return Ok(BackupConfig::default_for_vault(vault_id, default_dir));
        };

        let has_webdav_password = self
            .profile
            .load_webdav_backup_password(vault_id)
            .ok()
            .flatten()
            .is_some_and(|s| !s.is_empty());
        let effective_local_dir = self
            .effective_local_dir(vault_id, &rec.local_dir)
            .to_string_lossy()
            .into_owned();

        Ok(BackupConfig {
            vault_id,
            enabled: rec.enabled,
            target_kind: rec.target_kind,
            local_dir: rec.local_dir,
            effective_local_dir,
            include_attachments: rec.include_attachments,
            interval_minutes: clamp_backup_interval_minutes(rec.interval_minutes),
            max_retention: clamp_backup_max_retention(rec.max_retention),
            webdav_url: rec.webdav_url,
            webdav_username: rec.webdav_username,
            webdav_remote_path: rec.webdav_remote_path,
            has_webdav_password,
            last_backup_at_ms: rec.last_backup_at_ms,
            last_error: rec.last_error,
        })
    }

    pub fn configure(&self, req: ConfigureBackupRequest) -> Result<BackupConfig, CoreError> {
        let vault = self.storage.state_db().get_vault(req.vault_id)?;

        // Reject local backup directory inside vault root.
        let local_dir = req.local_dir.trim().to_string();
        if !local_dir.is_empty() {
            let cand = PathBuf::from(&local_dir);
            if !cand.is_absolute() {
                return Err(CoreError::new(
                    ErrorCode::InvalidPath,
                    "自定义本地备份目录必须使用绝对路径",
                ));
            }
            if let Ok(vault_canon) = std::fs::canonicalize(&vault.root_path) {
                let mut anc = Some(cand.as_path());
                while let Some(p) = anc {
                    if p.exists() {
                        if let Ok(p_canon) = std::fs::canonicalize(p)
                            && path_is_within_root(&p_canon, &vault_canon)
                        {
                            return Err(CoreError::new(
                                ErrorCode::InvalidPath,
                                "本地备份目录不能位于被备份笔记库目录内部",
                            ));
                        }
                        break;
                    }
                    anc = p.parent();
                }
            }
        }

        let webdav_url = match req
            .webdav_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(url) => Some(normalize_webdav_url(url)?),
            None => None,
        };
        let webdav_username = req
            .webdav_username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let webdav_remote_path = match req
            .webdav_remote_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(p) => Some(normalize_webdav_remote_path(p)?),
            None => None,
        };

        if req.target_kind.includes_webdav() && webdav_url.is_none() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "启用 WebDAV 备份目标时必须填写 WebDAV 服务器地址",
            ));
        }

        if req.clear_webdav_password {
            self.profile.remove_webdav_backup_password(req.vault_id);
        } else if let Some(pw) = req.webdav_password {
            if pw.is_empty() {
                self.profile.remove_webdav_backup_password(req.vault_id);
            } else {
                self.profile
                    .save_webdav_backup_password(req.vault_id, &pw)?;
            }
        }

        let existing = self.storage.state_db().get_backup_config(req.vault_id)?;
        let record = BackupConfigRecord {
            vault_id: req.vault_id,
            enabled: req.enabled,
            target_kind: req.target_kind,
            local_dir,
            include_attachments: req.include_attachments,
            interval_minutes: clamp_backup_interval_minutes(req.interval_minutes),
            max_retention: clamp_backup_max_retention(req.max_retention),
            webdav_url,
            webdav_username,
            webdav_remote_path,
            last_backup_at_ms: existing.as_ref().and_then(|e| e.last_backup_at_ms),
            last_error: None,
            updated_at_ms: now_unix_ms(),
        };
        self.storage.state_db().upsert_backup_config(&record)?;
        self.get_config(req.vault_id)
    }

    pub async fn create_backup(
        &self,
        req: CreateBackupRequest,
        trigger: BackupTriggerKind,
    ) -> Result<CreateBackupResponse, CoreError> {
        let started = Instant::now();
        let lock = self.vault_lock(req.vault_id);
        let _vault_guard = lock.lock().await;
        let _active_guard = ActiveBackupGuard::enter(
            Arc::clone(&self.active_jobs),
            Arc::clone(&self.activity_notify),
        );

        let vault = self.storage.state_db().get_vault(req.vault_id)?;
        let cfg = self.get_config(req.vault_id)?;
        let include_attachments = req.include_attachments.unwrap_or(cfg.include_attachments);
        let now_ms = now_unix_ms();

        // Explicit one-off local output path export
        if let Some(out_raw) = req
            .output_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let out_path = PathBuf::from(out_raw);
            let storage = Arc::clone(&self.storage);
            let cancel = Arc::clone(&self.cancel_flag);
            let vault_id = req.vault_id;
            let rec = tokio::task::spawn_blocking(move || {
                export_vault_backup_zip(
                    &storage,
                    &ExportBackupParams {
                        vault_id,
                        output_zip_path: &out_path,
                        include_attachments,
                        trigger,
                        location: BackupLocation::Local,
                    },
                    &cancel,
                )
            })
            .await
            .map_err(|err| CoreError::new(ErrorCode::Internal, format!("备份线程异常: {err}")))??;

            return Ok(CreateBackupResponse {
                local_backup: Some(rec),
                webdav_backup: None,
                pruned_local_count: 0,
                pruned_webdav_count: 0,
                elapsed_ms: started.elapsed().as_millis() as u64,
            });
        }

        let target_kind = req.target_kind.unwrap_or(cfg.target_kind);
        let file_name =
            build_backup_filename(&vault.display_name, trigger, req.label.as_deref(), now_ms);

        let local_dir = PathBuf::from(&cfg.effective_local_dir);
        let zip_work_path = if target_kind.includes_local() {
            local_dir.join(&file_name)
        } else {
            self.profile
                .cache_dir
                .join("backup-staging")
                .join(&file_name)
        };

        let storage = Arc::clone(&self.storage);
        let cancel = Arc::clone(&self.cancel_flag);
        let vault_id = req.vault_id;
        let zip_path_for_export = zip_work_path.clone();
        let exported = tokio::task::spawn_blocking(move || {
            export_vault_backup_zip(
                &storage,
                &ExportBackupParams {
                    vault_id,
                    output_zip_path: &zip_path_for_export,
                    include_attachments,
                    trigger,
                    location: BackupLocation::Local,
                },
                &cancel,
            )
        })
        .await
        .map_err(|err| CoreError::new(ErrorCode::Internal, format!("备份线程异常: {err}")))??;

        let mut local_backup: Option<BackupRecord> = None;
        let mut webdav_backup: Option<BackupRecord> = None;
        let mut pruned_local_count = 0usize;
        let mut pruned_webdav_count = 0usize;

        if target_kind.includes_local() {
            self.storage.state_db().insert_backup_record(&exported)?;
            local_backup = Some(exported.clone());
            pruned_local_count = self.prune_local_backups(req.vault_id, cfg.max_retention)?;
        }

        if target_kind.includes_webdav() {
            let upload_res = self
                .upload_backup_to_webdav(req.vault_id, &cfg, &exported, &zip_work_path)
                .await;
            if !target_kind.includes_local() {
                let _ = std::fs::remove_file(&zip_work_path);
            }
            match upload_res {
                Ok((dav_rec, pruned_dav)) => {
                    webdav_backup = Some(dav_rec);
                    pruned_webdav_count = pruned_dav;
                }
                Err(err) => {
                    self.record_backup_outcome(req.vault_id, None, Some(err.message.clone()));
                    return Err(err);
                }
            }
        }

        self.record_backup_outcome(req.vault_id, Some(now_ms), None);

        Ok(CreateBackupResponse {
            local_backup,
            webdav_backup,
            pruned_local_count,
            pruned_webdav_count,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    pub async fn list_backups(
        &self,
        req: ListBackupsRequest,
    ) -> Result<ListBackupsResponse, CoreError> {
        let cfg = self.get_config(req.vault_id)?;
        let vault = self.storage.state_db().get_vault(req.vault_id)?;

        // Reconcile DB local records with files still present on disk.
        let db_local = self
            .storage
            .state_db()
            .list_backup_records(req.vault_id, Some(BackupLocation::Local))?;
        let mut local_backups = Vec::new();
        let mut seen_local_names: HashSet<String> = HashSet::new();
        for rec in db_local {
            if Path::new(&rec.storage_path).exists() {
                seen_local_names.insert(rec.file_name.clone());
                local_backups.push(rec);
            }
        }

        // Also surface any unmanaged `.zip` backups sitting directly inside the vault's local backup folder.
        let local_dir = PathBuf::from(&cfg.effective_local_dir);
        if let Ok(read_dir) = std::fs::read_dir(&local_dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !name.to_ascii_lowercase().ends_with(".zip") || seen_local_names.contains(name) {
                    continue;
                }
                if let Ok(meta) = entry.metadata() {
                    let created_ms = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    local_backups.push(BackupRecord {
                        backup_id: format!("local:{name}"),
                        vault_id: req.vault_id,
                        vault_name: vault.display_name.clone(),
                        trigger: infer_trigger_from_name(name),
                        location: BackupLocation::Local,
                        file_name: name.to_string(),
                        storage_path: path.to_string_lossy().into_owned(),
                        archive_size_bytes: meta.len(),
                        file_count: 0,
                        markdown_count: 0,
                        canvas_count: 0,
                        attachment_count: 0,
                        content_hash: String::new(),
                        created_at_ms: created_ms,
                    });
                }
            }
        }
        local_backups.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));

        let mut webdav_backups = Vec::new();
        let mut webdav_error = None;

        if req.include_webdav
            && let Some(dav_url) = cfg.webdav_url.as_deref()
        {
            match self
                .list_webdav_backups(req.vault_id, &vault.display_name, dav_url, &cfg)
                .await
            {
                Ok(list) => webdav_backups = list,
                Err(err) => {
                    webdav_error = Some(err.message);
                    // Fall back to cached DB records so user can still inspect history offline.
                    webdav_backups = self
                        .storage
                        .state_db()
                        .list_backup_records(req.vault_id, Some(BackupLocation::WebDav))
                        .unwrap_or_default();
                }
            }
        }

        Ok(ListBackupsResponse {
            local_backups,
            webdav_backups,
            webdav_error,
        })
    }

    pub async fn delete_backup(
        &self,
        req: DeleteBackupRequest,
    ) -> Result<DeleteBackupResponse, CoreError> {
        let cfg = self.get_config(req.vault_id)?;
        let key = req.backup_id_or_name.trim();
        if key.is_empty() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "备份标识或文件名不能为空",
            ));
        }

        match req.location {
            BackupLocation::Local => {
                let rec = self.storage.state_db().get_backup_record(key)?;
                let (file_path, file_name, record_id) = if let Some(r) = rec {
                    (
                        PathBuf::from(&r.storage_path),
                        r.file_name,
                        Some(r.backup_id),
                    )
                } else {
                    let clean_name = Path::new(key)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .ok_or_else(|| CoreError::new(ErrorCode::InvalidPath, "无效的备份文件名"))?
                        .to_string();
                    (
                        PathBuf::from(&cfg.effective_local_dir).join(&clean_name),
                        clean_name,
                        None,
                    )
                };

                let mut deleted = false;
                if file_path.exists() {
                    std::fs::remove_file(&file_path).map_err(|err| {
                        CoreError::new(
                            ErrorCode::PermissionDenied,
                            format!("删除本地备份 `{}` 失败: {err}", file_path.display()),
                        )
                    })?;
                    deleted = true;
                }
                if let Some(id) = record_id {
                    deleted |= self.storage.state_db().delete_backup_record(&id)?;
                } else {
                    deleted |= self.storage.state_db().delete_backup_record_by_name(
                        req.vault_id,
                        BackupLocation::Local,
                        &file_name,
                    )?;
                }
                Ok(DeleteBackupResponse {
                    deleted,
                    location: BackupLocation::Local,
                    file_name,
                })
            }
            BackupLocation::WebDav => {
                let dav_url = cfg.webdav_url.as_deref().ok_or_else(|| {
                    CoreError::new(ErrorCode::InvalidPath, "尚未配置 WebDAV 备份地址")
                })?;
                let rec = self.storage.state_db().get_backup_record(key)?;
                let (file_name, record_id) = if let Some(r) = rec {
                    (r.file_name, Some(r.backup_id))
                } else {
                    let clean = Path::new(key)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .ok_or_else(|| {
                            CoreError::new(ErrorCode::InvalidPath, "无效的远端备份文件名")
                        })?
                        .to_string();
                    (clean, None)
                };
                let client = self.build_webdav_client(req.vault_id, dav_url, &cfg)?;
                let remote_dir = cfg.webdav_remote_path.as_deref().unwrap_or("");
                client
                    .delete(remote_dir, &file_name)
                    .await
                    .map_err(map_sync_err)?;
                if let Some(id) = record_id {
                    let _ = self.storage.state_db().delete_backup_record(&id);
                } else {
                    let _ = self.storage.state_db().delete_backup_record_by_name(
                        req.vault_id,
                        BackupLocation::WebDav,
                        &file_name,
                    );
                }
                Ok(DeleteBackupResponse {
                    deleted: true,
                    location: BackupLocation::WebDav,
                    file_name,
                })
            }
        }
    }

    pub async fn restore_backup(
        &self,
        req: RestoreBackupRequest,
    ) -> Result<RestoreBackupResponse, CoreError> {
        let _active_guard = ActiveBackupGuard::enter(
            Arc::clone(&self.active_jobs),
            Arc::clone(&self.activity_notify),
        );

        let key = req.backup_path_or_name.trim();
        if key.is_empty() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "恢复来源备份路径或文件名不能为空",
            ));
        }

        // Resolve local ZIP path (downloading to temp file first if stored on WebDAV).
        let mut temp_download: Option<PathBuf> = None;
        let zip_path: PathBuf = match req.location {
            BackupLocation::Local => {
                if let Some(rec) = self.storage.state_db().get_backup_record(key)? {
                    PathBuf::from(rec.storage_path)
                } else {
                    let direct = PathBuf::from(key);
                    if direct.is_file() {
                        direct
                    } else if let Some(vid) = req.vault_id {
                        let cfg = self.get_config(vid)?;
                        let candidate = PathBuf::from(&cfg.effective_local_dir).join(key);
                        if candidate.is_file() {
                            candidate
                        } else {
                            return Err(CoreError::new(
                                ErrorCode::NotFound,
                                format!("未找到本地备份文件 `{key}`"),
                            ));
                        }
                    } else {
                        return Err(CoreError::new(
                            ErrorCode::NotFound,
                            format!("未找到本地备份文件 `{key}`"),
                        ));
                    }
                }
            }
            BackupLocation::WebDav => {
                let vid = req.vault_id.ok_or_else(|| {
                    CoreError::new(
                        ErrorCode::InvalidPath,
                        "从 WebDAV 恢复备份时需要提供关联的笔记库 ID（用于读取 WebDAV 凭据）",
                    )
                })?;
                let cfg = self.get_config(vid)?;
                let dav_url = cfg.webdav_url.as_deref().ok_or_else(|| {
                    CoreError::new(ErrorCode::InvalidPath, "当前笔记库未配置 WebDAV 备份地址")
                })?;
                let file_name = if let Some(rec) = self.storage.state_db().get_backup_record(key)? {
                    rec.file_name
                } else {
                    Path::new(key)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .ok_or_else(|| {
                            CoreError::new(ErrorCode::InvalidPath, "无效的远端备份文件名")
                        })?
                        .to_string()
                };
                let client = self.build_webdav_client(vid, dav_url, &cfg)?;
                let remote_dir = cfg.webdav_remote_path.as_deref().unwrap_or("");
                let tmp = self.profile.cache_dir.join("restore-tmp").join(format!(
                    "restore-{}-{file_name}",
                    weftleaf_core::OperationId::new()
                        .to_string()
                        .replace('-', "")
                ));
                client
                    .download_to_file(remote_dir, &file_name, &tmp, &self.cancel_flag)
                    .await
                    .map_err(map_sync_err)?;
                temp_download = Some(tmp.clone());
                tmp
            }
        };

        let result = match req.mode {
            BackupRestoreMode::NewVault => {
                let target_root = req
                    .target_root_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .ok_or_else(|| {
                        CoreError::new(
                            ErrorCode::InvalidPath,
                            "恢复为新笔记库时必须指定目标空目录路径",
                        )
                    })?;
                let storage = Arc::clone(&self.storage);
                let cancel = Arc::clone(&self.cancel_flag);
                let zip_clone = zip_path.clone();
                let new_name = req.new_vault_name.clone();
                let outcome = tokio::task::spawn_blocking(move || {
                    restore_backup_as_new_vault(
                        &storage,
                        &zip_clone,
                        &target_root,
                        new_name.as_deref(),
                        &cancel,
                    )
                })
                .await
                .map_err(|err| {
                    CoreError::new(ErrorCode::Internal, format!("恢复线程异常: {err}"))
                })??;

                if let Some(indexer) = &self.indexer
                    && let Err(err) = indexer.trigger_scan(outcome.vault_id)
                {
                    warn!(
                        vault_id = %outcome.vault_id,
                        error = %err,
                        "unable to trigger post-restore index scan"
                    );
                }

                Ok(RestoreBackupResponse {
                    vault_id: outcome.vault_id,
                    vault_name: outcome.vault_name,
                    root_path: outcome.root_path.to_string_lossy().into_owned(),
                    mode: outcome.mode,
                    safety_backup: None,
                    restored_files: outcome.restored_files,
                    archived_stale_files: outcome.archived_stale_files,
                    skipped_system_files: outcome.skipped_system_files,
                    elapsed_ms: outcome.elapsed_ms,
                })
            }
            BackupRestoreMode::OverwriteExisting => {
                let target_vault_id = req.vault_id.ok_or_else(|| {
                    CoreError::new(ErrorCode::InvalidPath, "覆盖恢复模式必须指定目标笔记库 ID")
                })?;

                // Mandatory pre-restore safety backup BEFORE modifying any file in the target vault.
                let safety_resp = self
                    .create_backup(
                        CreateBackupRequest {
                            vault_id: target_vault_id,
                            target_kind: Some(BackupTargetKind::Local),
                            include_attachments: Some(true),
                            label: Some("pre-restore".to_string()),
                            output_path: None,
                        },
                        BackupTriggerKind::PreRestore,
                    )
                    .await?;
                let safety_backup = safety_resp.local_backup;

                let lock = self.vault_lock(target_vault_id);
                let _vault_guard = lock.lock().await;
                let storage = Arc::clone(&self.storage);
                let cancel = Arc::clone(&self.cancel_flag);
                let zip_clone = zip_path.clone();
                let outcome = tokio::task::spawn_blocking(move || {
                    restore_backup_into_existing_vault(
                        &storage,
                        target_vault_id,
                        &zip_clone,
                        &cancel,
                    )
                })
                .await
                .map_err(|err| {
                    CoreError::new(ErrorCode::Internal, format!("恢复线程异常: {err}"))
                })??;

                if let Some(indexer) = &self.indexer
                    && let Err(err) = indexer.trigger_scan(target_vault_id)
                {
                    warn!(
                        vault_id = %target_vault_id,
                        error = %err,
                        "unable to trigger post-restore index scan"
                    );
                }

                Ok(RestoreBackupResponse {
                    vault_id: outcome.vault_id,
                    vault_name: outcome.vault_name,
                    root_path: outcome.root_path.to_string_lossy().into_owned(),
                    mode: outcome.mode,
                    safety_backup,
                    restored_files: outcome.restored_files,
                    archived_stale_files: outcome.archived_stale_files,
                    skipped_system_files: outcome.skipped_system_files,
                    elapsed_ms: outcome.elapsed_ms,
                })
            }
        };

        if let Some(tmp) = temp_download {
            let _ = std::fs::remove_file(tmp);
        }

        result
    }

    async fn upload_backup_to_webdav(
        &self,
        vault_id: VaultId,
        cfg: &BackupConfig,
        exported: &BackupRecord,
        local_zip_path: &Path,
    ) -> Result<(BackupRecord, usize), CoreError> {
        let dav_url = cfg
            .webdav_url
            .as_deref()
            .ok_or_else(|| CoreError::new(ErrorCode::InvalidPath, "尚未配置 WebDAV 备份地址"))?;
        let remote_dir = cfg.webdav_remote_path.as_deref().unwrap_or("");
        let client = self.build_webdav_client(vault_id, dav_url, cfg)?;
        client
            .ensure_collection(remote_dir)
            .await
            .map_err(map_sync_err)?;
        client
            .upload_file(
                remote_dir,
                &exported.file_name,
                local_zip_path,
                &self.cancel_flag,
            )
            .await
            .map_err(map_sync_err)?;

        let remote_storage_path = if remote_dir.is_empty() {
            format!("{}/{}", dav_url.trim_end_matches('/'), exported.file_name)
        } else {
            format!(
                "{}/{}/{}",
                dav_url.trim_end_matches('/'),
                remote_dir.trim_matches('/'),
                exported.file_name
            )
        };

        let mut dav_rec = exported.clone();
        dav_rec.backup_id = format!(
            "bk_{}",
            weftleaf_core::OperationId::new()
                .to_string()
                .replace('-', "")
        );
        dav_rec.location = BackupLocation::WebDav;
        dav_rec.storage_path = remote_storage_path;
        self.storage.state_db().insert_backup_record(&dav_rec)?;

        let pruned = self
            .prune_webdav_backups(vault_id, &client, remote_dir, cfg.max_retention)
            .await
            .unwrap_or(0);
        Ok((dav_rec, pruned))
    }

    async fn list_webdav_backups(
        &self,
        vault_id: VaultId,
        vault_name: &str,
        dav_url: &str,
        cfg: &BackupConfig,
    ) -> Result<Vec<BackupRecord>, CoreError> {
        let client = self.build_webdav_client(vault_id, dav_url, cfg)?;
        let remote_dir = cfg.webdav_remote_path.as_deref().unwrap_or("");
        let entries = client
            .propfind_depth_one(remote_dir, "")
            .await
            .map_err(map_sync_err)?;

        let db_rows = self
            .storage
            .state_db()
            .list_backup_records(vault_id, Some(BackupLocation::WebDav))?;
        let mut by_name: HashMap<String, BackupRecord> = db_rows
            .into_iter()
            .map(|r| (r.file_name.clone(), r))
            .collect();

        let mut out = Vec::new();
        for entry in entries {
            if entry.is_dir || !entry.relative_path.to_ascii_lowercase().ends_with(".zip") {
                continue;
            }
            let file_name = entry.relative_path.clone();
            if let Some(rec) = by_name.remove(&file_name) {
                out.push(rec);
            } else {
                let storage_path = if remote_dir.is_empty() {
                    format!("{}/{file_name}", dav_url.trim_end_matches('/'))
                } else {
                    format!(
                        "{}/{}/{file_name}",
                        dav_url.trim_end_matches('/'),
                        remote_dir.trim_matches('/')
                    )
                };
                out.push(BackupRecord {
                    backup_id: format!("webdav:{file_name}"),
                    vault_id,
                    vault_name: vault_name.to_string(),
                    trigger: infer_trigger_from_name(&file_name),
                    location: BackupLocation::WebDav,
                    file_name,
                    storage_path,
                    archive_size_bytes: entry.content_length.unwrap_or(0),
                    file_count: 0,
                    markdown_count: 0,
                    canvas_count: 0,
                    attachment_count: 0,
                    content_hash: entry.etag.unwrap_or_default(),
                    created_at_ms: 0,
                });
            }
        }
        out.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| b.file_name.cmp(&a.file_name))
        });
        Ok(out)
    }

    fn prune_local_backups(
        &self,
        vault_id: VaultId,
        max_retention: usize,
    ) -> Result<usize, CoreError> {
        let all = self
            .storage
            .state_db()
            .list_backup_records(vault_id, Some(BackupLocation::Local))?;
        let mut regular = Vec::new();
        let mut pre_restore = Vec::new();
        for rec in all {
            if rec.trigger == BackupTriggerKind::PreRestore {
                pre_restore.push(rec);
            } else {
                regular.push(rec);
            }
        }

        let mut pruned = 0usize;
        for stale in regular.into_iter().skip(max_retention) {
            let _ = std::fs::remove_file(&stale.storage_path);
            let _ = self
                .storage
                .state_db()
                .delete_backup_record(&stale.backup_id);
            pruned += 1;
        }
        for stale in pre_restore.into_iter().skip(MAX_PRE_RESTORE_SAFETY_BACKUPS) {
            let _ = std::fs::remove_file(&stale.storage_path);
            let _ = self
                .storage
                .state_db()
                .delete_backup_record(&stale.backup_id);
            pruned += 1;
        }
        Ok(pruned)
    }

    async fn prune_webdav_backups(
        &self,
        vault_id: VaultId,
        client: &WebDavClient,
        remote_dir: &str,
        max_retention: usize,
    ) -> Result<usize, CoreError> {
        let all = self
            .storage
            .state_db()
            .list_backup_records(vault_id, Some(BackupLocation::WebDav))?;
        let mut pruned = 0usize;
        for stale in all.into_iter().skip(max_retention) {
            let _ = client.delete(remote_dir, &stale.file_name).await;
            let _ = self
                .storage
                .state_db()
                .delete_backup_record(&stale.backup_id);
            pruned += 1;
        }
        Ok(pruned)
    }

    fn build_webdav_client(
        &self,
        vault_id: VaultId,
        dav_url: &str,
        cfg: &BackupConfig,
    ) -> Result<WebDavClient, CoreError> {
        let username = cfg.webdav_username.as_deref().unwrap_or("");
        let password = self
            .profile
            .load_webdav_backup_password(vault_id)?
            .unwrap_or_default();
        WebDavClient::new(dav_url, username, password).map_err(map_sync_err)
    }

    fn record_backup_outcome(
        &self,
        vault_id: VaultId,
        last_backup_at_ms: Option<i64>,
        last_error: Option<String>,
    ) {
        if let Ok(Some(mut rec)) = self.storage.state_db().get_backup_config(vault_id) {
            if let Some(ts) = last_backup_at_ms {
                rec.last_backup_at_ms = Some(ts);
            }
            rec.last_error = last_error;
            rec.updated_at_ms = now_unix_ms();
            let _ = self.storage.state_db().upsert_backup_config(&rec);
        }
    }

    async fn run_due_scheduled_backups(&self) {
        let configs = match self.storage.state_db().list_enabled_backup_configs() {
            Ok(list) => list,
            Err(err) => {
                warn!(error = %err, "failed to load scheduled backup configs");
                return;
            }
        };
        let now_ms = now_unix_ms();
        for cfg in configs {
            let interval_ms =
                (clamp_backup_interval_minutes(cfg.interval_minutes) as i64).saturating_mul(60_000);
            let due = match cfg.last_backup_at_ms {
                None => true,
                Some(last) => now_ms.saturating_sub(last) >= interval_ms,
            };
            if !due {
                continue;
            }
            info!(vault_id = %cfg.vault_id, "running scheduled vault backup");
            let res = self
                .create_backup(
                    CreateBackupRequest {
                        vault_id: cfg.vault_id,
                        target_kind: Some(cfg.target_kind),
                        include_attachments: Some(cfg.include_attachments),
                        label: None,
                        output_path: None,
                    },
                    BackupTriggerKind::Scheduled,
                )
                .await;
            if let Err(err) = res {
                warn!(vault_id = %cfg.vault_id, error = %err, "scheduled backup failed");
            }
        }
    }
}

fn infer_trigger_from_name(file_name: &str) -> BackupTriggerKind {
    let lower = file_name.to_ascii_lowercase();
    if lower.contains("pre_restore") || lower.contains("pre-restore") {
        BackupTriggerKind::PreRestore
    } else if lower.contains("scheduled") {
        BackupTriggerKind::Scheduled
    } else {
        BackupTriggerKind::Manual
    }
}

fn map_sync_err(err: SyncError) -> CoreError {
    match err {
        SyncError::Unauthorized(msg) | SyncError::Forbidden(msg) => {
            CoreError::new(ErrorCode::PermissionDenied, msg)
        }
        SyncError::BadRequest(msg) => CoreError::new(ErrorCode::InvalidPath, msg),
        SyncError::Cancelled => CoreError::new(ErrorCode::Cancelled, "备份任务已取消"),
        SyncError::Storage(core) => core,
        SyncError::Io(io) => CoreError::new(ErrorCode::SourceUnreadable, io.to_string()),
        other => CoreError::new(ErrorCode::Internal, other.to_string()),
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

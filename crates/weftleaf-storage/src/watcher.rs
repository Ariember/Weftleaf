//! Filesystem watcher adapter built on `notify 9.0.0` (spec section 11.3).
//!
//! Watcher events are strictly treated as *hints* (never sole truth): overflow, errors,
//! or directory-level changes emit `NeedsReconcile` so the daemon scheduler triggers a
//! bounded incremental reconciliation scan.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tracing::{info, warn};
use weftleaf_core::{CoreError, ErrorCode, VaultId};

use crate::indexer::{is_markdown_path, should_ignore_entry_name};
use crate::path_security::{path_is_within_root, strip_verbatim_prefix, validate_relative_path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultWatchHint {
    /// A single Markdown file path within `vault_id` was created, modified, renamed, or deleted.
    PathChanged {
        vault_id: VaultId,
        relative_path: String,
    },
    /// Watcher observed overflow, an OS error, or a directory-level change requiring reconcile scan.
    NeedsReconcile { vault_id: VaultId, reason: String },
}

type HintCallback = Arc<dyn Fn(VaultWatchHint) + Send + Sync>;

/// Manages recursive OS watches for active vaults behind `weftleafd`.
pub struct VaultWatcherManager {
    watcher: Mutex<RecommendedWatcher>,
    watched_roots: Arc<RwLock<HashMap<VaultId, PathBuf>>>,
}

impl VaultWatcherManager {
    pub fn new(
        on_hint: impl Fn(VaultWatchHint) + Send + Sync + 'static,
    ) -> Result<Self, CoreError> {
        let watched_roots: Arc<RwLock<HashMap<VaultId, PathBuf>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let roots_for_cb = Arc::clone(&watched_roots);
        let cb: HintCallback = Arc::new(on_hint);

        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            handle_notify_result(res, &roots_for_cb, &cb);
        })
        .map_err(|err| {
            CoreError::new(
                ErrorCode::Internal,
                format!("failed to initialize filesystem watcher: {err}"),
            )
        })?;

        Ok(Self {
            watcher: Mutex::new(watcher),
            watched_roots,
        })
    }

    /// Starts watching `vault_root` recursively for `vault_id` if not already watched.
    pub fn watch_vault(&self, vault_id: VaultId, vault_root: &Path) -> Result<(), CoreError> {
        let canonical =
            strip_verbatim_prefix(std::fs::canonicalize(vault_root).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("cannot canonicalize vault root for watcher: {err}"),
                )
            })?);

        if let Ok(roots) = self.watched_roots.read()
            && roots.get(&vault_id).is_some_and(|p| p == &canonical)
        {
            return Ok(());
        }

        {
            let mut w = self
                .watcher
                .lock()
                .map_err(|_| CoreError::new(ErrorCode::Internal, "vault watcher mutex poisoned"))?;
            w.watch(&canonical, RecursiveMode::Recursive)
                .map_err(|err| {
                    CoreError::new(
                        ErrorCode::SourceUnreadable,
                        format!(
                            "failed to watch vault directory {}: {err}",
                            canonical.display()
                        ),
                    )
                })?;
        }

        if let Ok(mut roots) = self.watched_roots.write() {
            roots.insert(vault_id, canonical.clone());
        }
        info!(vault_id = %vault_id, root = %canonical.display(), "started filesystem watcher for vault");
        Ok(())
    }

    pub fn unwatch_vault(&self, vault_id: VaultId) {
        let removed = if let Ok(mut roots) = self.watched_roots.write() {
            roots.remove(&vault_id)
        } else {
            None
        };
        if let Some(path) = removed
            && let Ok(mut w) = self.watcher.lock()
        {
            let _ = w.unwatch(&path);
        }
    }
}

fn handle_notify_result(
    res: notify::Result<Event>,
    watched_roots: &RwLock<HashMap<VaultId, PathBuf>>,
    cb: &HintCallback,
) {
    let snapshot: Vec<(VaultId, PathBuf)> = match watched_roots.read() {
        Ok(guard) => guard.iter().map(|(&id, p)| (id, p.clone())).collect(),
        Err(_) => return,
    };
    if snapshot.is_empty() {
        return;
    }

    match res {
        Ok(event) => {
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }

            if event.need_rescan() {
                for (vault_id, _) in &snapshot {
                    cb(VaultWatchHint::NeedsReconcile {
                        vault_id: *vault_id,
                        reason: "watcher flagged rescan (event buffer overflow)".to_string(),
                    });
                }
                return;
            }

            let is_dir_or_rename_any = matches!(
                event.kind,
                EventKind::Modify(notify::event::ModifyKind::Name(_))
                    | EventKind::Remove(_)
                    | EventKind::Create(notify::event::CreateKind::Folder)
            );

            for raw_path in &event.paths {
                let clean_path = strip_verbatim_prefix(raw_path.clone());
                for (vault_id, root) in &snapshot {
                    if !path_is_within_root(&clean_path, root) {
                        continue;
                    }
                    let Ok(rel_os) = clean_path.strip_prefix(root) else {
                        continue;
                    };
                    if rel_os.as_os_str().is_empty() {
                        continue;
                    }

                    // Ignore internal / VCS / temporary directories and files.
                    let mut ignored = false;
                    for comp in rel_os.components() {
                        let name = comp.as_os_str().to_string_lossy();
                        if should_ignore_entry_name(&name) {
                            ignored = true;
                            break;
                        }
                    }
                    if ignored {
                        continue;
                    }

                    let rel_str = rel_os.to_string_lossy().replace('\\', "/");
                    if is_markdown_path(&rel_str) {
                        if let Ok(validated) = validate_relative_path(&rel_str, false) {
                            cb(VaultWatchHint::PathChanged {
                                vault_id: *vault_id,
                                relative_path: validated,
                            });
                        }
                    } else if is_dir_or_rename_any && !rel_str.contains('.') {
                        // A folder may have been renamed, moved, or deleted on Windows without
                        // individual child events; request a bounded incremental reconcile.
                        cb(VaultWatchHint::NeedsReconcile {
                            vault_id: *vault_id,
                            reason: format!("directory-level change observed at `{rel_str}`"),
                        });
                    }
                }
            }
        }
        Err(err) => {
            warn!(error = %err, "filesystem watcher reported error; requesting vault reconcile");
            for (vault_id, _) in &snapshot {
                cb(VaultWatchHint::NeedsReconcile {
                    vault_id: *vault_id,
                    reason: format!("watcher error: {err}"),
                });
            }
        }
    }
}

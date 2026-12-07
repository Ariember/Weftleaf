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

use crate::path_security::{path_is_within_root, strip_verbatim_prefix, validate_relative_path};
use crate::vault_scanner::{
    VaultFileKind, classify_vault_file_kind, is_markdown_path, should_ignore_entry_name,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultWatchHint {
    /// A single syncable file path (Markdown, Canvas, or Attachment) within `vault_id`
    /// was created, modified, renamed, or deleted.
    PathChanged {
        vault_id: VaultId,
        relative_path: String,
        kind: VaultFileKind,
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
            for hint in classify_watch_event(&event, &snapshot) {
                cb(hint);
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

/// Pure event classification helper separating OS notify delivery from vault hint routing.
///
/// Handles Markdown, Canvas, attachments, and dotted directory names (such as `assets.v2/`)
/// without filtering directory renames/deletes on whether the path contains a dot.
pub(crate) fn classify_watch_event(
    event: &Event,
    snapshot: &[(VaultId, PathBuf)],
) -> Vec<VaultWatchHint> {
    if matches!(event.kind, EventKind::Access(_)) {
        return Vec::new();
    }

    if event.need_rescan() {
        return snapshot
            .iter()
            .map(|(vault_id, _)| VaultWatchHint::NeedsReconcile {
                vault_id: *vault_id,
                reason: "watcher flagged rescan (event buffer overflow)".to_string(),
            })
            .collect();
    }

    let is_explicit_folder_event = matches!(
        event.kind,
        EventKind::Create(notify::event::CreateKind::Folder)
            | EventKind::Remove(notify::event::RemoveKind::Folder)
    );
    let is_explicit_file_remove = matches!(
        event.kind,
        EventKind::Remove(notify::event::RemoveKind::File)
    );
    let is_rename_or_remove = matches!(
        event.kind,
        EventKind::Modify(notify::event::ModifyKind::Name(_)) | EventKind::Remove(_)
    );

    let mut hints = Vec::new();
    for raw_path in &event.paths {
        let clean_path = strip_verbatim_prefix(raw_path.clone());
        for (vault_id, root) in snapshot {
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
            let disk_meta = std::fs::symlink_metadata(&clean_path).ok();

            if is_explicit_folder_event || disk_meta.as_ref().is_some_and(|m| m.is_dir()) {
                // Any directory creation, rename, move, or removal (including dotted directory
                // names like `assets.v2/`) triggers a bounded reconcile scan.
                hints.push(VaultWatchHint::NeedsReconcile {
                    vault_id: *vault_id,
                    reason: format!("directory-level change observed at `{rel_str}`"),
                });
                continue;
            }

            if disk_meta.as_ref().is_some_and(|m| m.is_file()) || is_explicit_file_remove {
                if let Ok(validated) = validate_relative_path(&rel_str, false) {
                    let kind = classify_vault_file_kind(&validated);
                    hints.push(VaultWatchHint::PathChanged {
                        vault_id: *vault_id,
                        relative_path: validated,
                        kind,
                    });
                }
                continue;
            }

            // Target no longer exists on disk (e.g., Windows `Modify(Name(From))` or
            // `Remove(Any)` where the OS does not always distinguish a removed file vs folder).
            if is_rename_or_remove {
                if is_markdown_path(&rel_str) {
                    if let Ok(validated) = validate_relative_path(&rel_str, false) {
                        hints.push(VaultWatchHint::PathChanged {
                            vault_id: *vault_id,
                            relative_path: validated,
                            kind: VaultFileKind::Markdown,
                        });
                    }
                } else {
                    // Could be a renamed/removed dotted directory (`assets.v2/`) or non-Markdown
                    // asset; request a bounded reconcile scan so neither child files nor
                    // attachments are missed.
                    hints.push(VaultWatchHint::NeedsReconcile {
                        vault_id: *vault_id,
                        reason: format!(
                            "directory or rename/remove change observed at `{rel_str}`"
                        ),
                    });
                }
            } else if let Ok(validated) = validate_relative_path(&rel_str, false) {
                let kind = classify_vault_file_kind(&validated);
                hints.push(VaultWatchHint::PathChanged {
                    vault_id: *vault_id,
                    relative_path: validated,
                    kind,
                });
            }
        }
    }

    hints
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, DataChange, ModifyKind, RemoveKind, RenameMode};

    #[test]
    fn dotted_directory_create_rename_and_delete_all_trigger_reconcile() {
        let tmp = tempfile::tempdir().unwrap();
        let root = strip_verbatim_prefix(std::fs::canonicalize(tmp.path()).unwrap());
        let vault_id = VaultId::new();
        let snapshot = vec![(vault_id, root.clone())];

        // Existing dotted directory `assets.v2/` renamed-to or created on disk.
        let assets_v2 = root.join("assets.v2");
        std::fs::create_dir(&assets_v2).unwrap();
        let create_ev = Event::new(EventKind::Create(CreateKind::Any)).add_path(assets_v2.clone());
        let hints = classify_watch_event(&create_ev, &snapshot);
        assert!(matches!(
            hints.as_slice(),
            [VaultWatchHint::NeedsReconcile { vault_id: vid, .. }] if *vid == vault_id
        ));

        // Renamed-from dotted directory `assets.v1/` no longer present on disk.
        let assets_v1 = root.join("assets.v1");
        let rename_from_ev = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::From)))
            .add_path(assets_v1.clone());
        let hints = classify_watch_event(&rename_from_ev, &snapshot);
        assert!(matches!(
            hints.as_slice(),
            [VaultWatchHint::NeedsReconcile { vault_id: vid, .. }] if *vid == vault_id
        ));

        // Removed dotted directory with ambiguous `Remove(Any)` (common on Windows).
        let remove_ev = Event::new(EventKind::Remove(RemoveKind::Any)).add_path(assets_v1);
        let hints = classify_watch_event(&remove_ev, &snapshot);
        assert!(matches!(
            hints.as_slice(),
            [VaultWatchHint::NeedsReconcile { vault_id: vid, .. }] if *vid == vault_id
        ));
    }

    #[test]
    fn emits_typed_path_hints_for_markdown_canvas_and_attachments_while_ignoring_temps() {
        let tmp = tempfile::tempdir().unwrap();
        let root = strip_verbatim_prefix(std::fs::canonicalize(tmp.path()).unwrap());
        let vault_id = VaultId::new();
        let snapshot = vec![(vault_id, root.clone())];

        std::fs::create_dir_all(root.join("assets.v2")).unwrap();
        let md = root.join("notes.md");
        let canvas = root.join("board.canvas");
        let png = root.join("assets.v2/fig.png");
        let tmp_file = root.join(".weftleaf-remote-1.tmp");
        std::fs::write(&md, "# Hi").unwrap();
        std::fs::write(&canvas, "{}").unwrap();
        std::fs::write(&png, b"\x89PNG").unwrap();
        std::fs::write(&tmp_file, b"tmp").unwrap();

        let ev = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
            .add_path(md)
            .add_path(canvas)
            .add_path(png)
            .add_path(tmp_file);
        let hints = classify_watch_event(&ev, &snapshot);
        assert_eq!(
            hints,
            vec![
                VaultWatchHint::PathChanged {
                    vault_id,
                    relative_path: "notes.md".to_string(),
                    kind: VaultFileKind::Markdown,
                },
                VaultWatchHint::PathChanged {
                    vault_id,
                    relative_path: "board.canvas".to_string(),
                    kind: VaultFileKind::Canvas,
                },
                VaultWatchHint::PathChanged {
                    vault_id,
                    relative_path: "assets.v2/fig.png".to_string(),
                    kind: VaultFileKind::Attachment,
                },
            ]
        );
    }

    #[test]
    fn overflow_rescan_flag_emits_reconcile_for_all_vaults() {
        let tmp = tempfile::tempdir().unwrap();
        let root = strip_verbatim_prefix(std::fs::canonicalize(tmp.path()).unwrap());
        let v1 = VaultId::new();
        let v2 = VaultId::new();
        let snapshot = vec![(v1, root.clone()), (v2, root)];

        let ev = Event::new(EventKind::Any).set_flag(notify::event::Flag::Rescan);
        let hints = classify_watch_event(&ev, &snapshot);
        assert_eq!(hints.len(), 2);
        assert!(
            hints
                .iter()
                .all(|h| matches!(h, VaultWatchHint::NeedsReconcile { .. }))
        );
    }
}

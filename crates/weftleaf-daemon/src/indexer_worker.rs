//! Bounded priority background indexer and watcher coordinator for `weftleafd`
//! (spec sections 11.2, 11.3, 20.1–20.3).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tracing::{info, warn};
use weftleaf_core::{CoreError, ErrorCode, IndexRebuildReport, VaultId, VaultIndexPort};
use weftleaf_storage::{LocalVaultIndex, VaultWatchHint, VaultWatcherManager};

const WATCHER_DEBOUNCE: Duration = Duration::from_millis(220);
const MAX_CONCURRENT_INDEX_JOBS: usize = 2;

enum IndexEvent {
    HighPriorityPath {
        vault_id: VaultId,
        relative_path: String,
    },
    WatchHint(VaultWatchHint),
    ScanVault {
        vault_id: VaultId,
    },
    RebuildVault {
        vault_id: VaultId,
        reply: oneshot::Sender<Result<IndexRebuildReport, CoreError>>,
    },
}

/// Handle owned by `DaemonState` to schedule bounded indexing & manage vault watchers.
pub struct IndexerCoordinator {
    index: Arc<LocalVaultIndex>,
    watcher: Option<VaultWatcherManager>,
    hi_tx: mpsc::Sender<(VaultId, String)>,
    ev_tx: mpsc::Sender<IndexEvent>,
    watched_vaults: Arc<Mutex<HashSet<VaultId>>>,
    vault_cancels: Arc<Mutex<HashMap<VaultId, Arc<AtomicBool>>>>,
}

impl IndexerCoordinator {
    pub fn start(index: Arc<LocalVaultIndex>, shutdown_rx: watch::Receiver<bool>) -> Arc<Self> {
        let (hi_tx, hi_rx) = mpsc::channel::<(VaultId, String)>(256);
        let (ev_tx, ev_rx) = mpsc::channel::<IndexEvent>(512);
        let overflow_reconcile = Arc::new(AtomicBool::new(false));
        let watched_vaults = Arc::new(Mutex::new(HashSet::new()));
        let vault_cancels: Arc<Mutex<HashMap<VaultId, Arc<AtomicBool>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let watch_tx = ev_tx.clone();
        let watch_overflow = Arc::clone(&overflow_reconcile);
        let watcher = match VaultWatcherManager::new(move |hint| {
            if watch_tx.try_send(IndexEvent::WatchHint(hint)).is_err() {
                watch_overflow.store(true, Ordering::SeqCst);
            }
        }) {
            Ok(w) => Some(w),
            Err(err) => {
                warn!(error = %err, "unable to start OS filesystem watcher; startup/manual scans remain active");
                None
            }
        };

        let coordinator = Arc::new(Self {
            index: Arc::clone(&index),
            watcher,
            hi_tx,
            ev_tx,
            watched_vaults: Arc::clone(&watched_vaults),
            vault_cancels: Arc::clone(&vault_cancels),
        });

        tokio::spawn(run_coordinator_loop(
            index,
            hi_rx,
            ev_rx,
            overflow_reconcile,
            watched_vaults,
            vault_cancels,
            shutdown_rx,
        ));

        coordinator
    }

    pub fn index(&self) -> &Arc<LocalVaultIndex> {
        &self.index
    }

    /// Registers a watcher for `vault_id` and queues an initial incremental scan (non-blocking).
    pub fn ensure_vault_watched_and_scanned(&self, vault_id: VaultId, root_path: &Path) {
        if let Some(watcher) = &self.watcher
            && let Err(err) = watcher.watch_vault(vault_id, root_path)
        {
            warn!(vault_id = %vault_id, error = %err, "failed to attach watcher to vault");
        }
        if let Ok(mut set) = self.watched_vaults.lock() {
            set.insert(vault_id);
        }
        self.trigger_scan(vault_id);
    }

    /// Cancels in-flight scans, detaches the filesystem watcher, and clears derived index rows
    /// for a vault being unregistered from Weftleaf.
    pub fn unwatch_and_clear_vault(&self, vault_id: VaultId) {
        if let Ok(mut map) = self.vault_cancels.lock()
            && let Some(flag) = map.remove(&vault_id)
        {
            flag.store(true, Ordering::SeqCst);
        }
        if let Some(watcher) = &self.watcher {
            watcher.unwatch_vault(vault_id);
        }
        if let Ok(mut set) = self.watched_vaults.lock() {
            set.remove(&vault_id);
        }
        if let Err(err) = self.index.clear_vault_index(vault_id) {
            warn!(vault_id = %vault_id, error = %err, "failed to clear derived index for removed vault");
        }
    }

    /// Immediately schedules a single saved/created path ahead of lower-priority background work.
    pub fn enqueue_high_priority_path(&self, vault_id: VaultId, relative_path: String) {
        self.index.mark_vault_stale(vault_id);
        if self
            .hi_tx
            .try_send((vault_id, relative_path.clone()))
            .is_err()
        {
            let _ = self.ev_tx.try_send(IndexEvent::HighPriorityPath {
                vault_id,
                relative_path,
            });
        }
    }

    /// Resolves `source_id` to its vault-relative path and enqueues immediate reindexing.
    pub fn enqueue_high_priority_source(
        &self,
        vault_id: VaultId,
        source_id: weftleaf_core::SourceId,
    ) {
        self.index.mark_vault_stale(vault_id);
        let idx = Arc::clone(&self.index);
        tokio::spawn(async move {
            let res =
                tokio::task::spawn_blocking(move || idx.index_source_id(vault_id, source_id)).await;
            if let Ok(Err(err)) = res {
                warn!(
                    vault_id = %vault_id,
                    source_id = %source_id,
                    error = %err,
                    "post-save incremental indexing failed (saved file remains intact)"
                );
            }
        });
    }

    pub fn trigger_scan(&self, vault_id: VaultId) {
        let _ = self.ev_tx.try_send(IndexEvent::ScanVault { vault_id });
    }

    /// Cancels any ongoing incremental scan for `vault_id` and executes a clean derived-index rebuild.
    pub async fn rebuild_vault(&self, vault_id: VaultId) -> Result<IndexRebuildReport, CoreError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.ev_tx
            .send(IndexEvent::RebuildVault {
                vault_id,
                reply: reply_tx,
            })
            .await
            .map_err(|_| {
                CoreError::new(
                    ErrorCode::IndexUnavailable,
                    "indexer coordinator is shutting down",
                )
            })?;

        reply_rx.await.map_err(|_| {
            CoreError::new(
                ErrorCode::Cancelled,
                "index rebuild task terminated before completing",
            )
        })?
    }

    pub fn cancel_all(&self) {
        if let Ok(map) = self.vault_cancels.lock() {
            for flag in map.values() {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }
}

fn replace_vault_cancel_token(
    vault_cancels: &Mutex<HashMap<VaultId, Arc<AtomicBool>>>,
    vault_id: VaultId,
) -> Arc<AtomicBool> {
    let next = Arc::new(AtomicBool::new(false));
    if let Ok(mut map) = vault_cancels.lock()
        && let Some(prev) = map.insert(vault_id, Arc::clone(&next))
    {
        prev.store(true, Ordering::SeqCst);
    }
    next
}

async fn run_coordinator_loop(
    index: Arc<LocalVaultIndex>,
    mut hi_rx: mpsc::Receiver<(VaultId, String)>,
    mut ev_rx: mpsc::Receiver<IndexEvent>,
    overflow_reconcile: Arc<AtomicBool>,
    watched_vaults: Arc<Mutex<HashSet<VaultId>>>,
    vault_cancels: Arc<Mutex<HashMap<VaultId, Arc<AtomicBool>>>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_INDEX_JOBS));
    let mut debounced_paths: HashSet<(VaultId, String)> = HashSet::new();
    let mut debounced_reconciles: HashSet<VaultId> = HashSet::new();
    let mut flush_deadline: Option<tokio::time::Instant> = None;

    loop {
        let sleep_fut = async {
            if let Some(deadline) = flush_deadline {
                tokio::time::sleep_until(deadline).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            biased;

            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    if let Ok(map) = vault_cancels.lock() {
                        for flag in map.values() {
                            flag.store(true, Ordering::SeqCst);
                        }
                    }
                    break;
                }
            }

            // Priority 1: Immediate single-path indexing triggered by user saves/creates.
            Some((vault_id, rel_path)) = hi_rx.recv() => {
                debounced_paths.remove(&(vault_id, rel_path.clone()));
                spawn_single_path_job(Arc::clone(&index), Arc::clone(&sem), vault_id, rel_path);
            }

            // Priority 2: Explicit scans, rebuilds, and watcher hints.
            Some(ev) = ev_rx.recv() => {
                match ev {
                    IndexEvent::HighPriorityPath { vault_id, relative_path } => {
                        debounced_paths.remove(&(vault_id, relative_path.clone()));
                        spawn_single_path_job(Arc::clone(&index), Arc::clone(&sem), vault_id, relative_path);
                    }
                    IndexEvent::WatchHint(hint) => {
                        match hint {
                            VaultWatchHint::PathChanged { vault_id, relative_path } => {
                                index.mark_vault_stale(vault_id);
                                debounced_paths.insert((vault_id, relative_path));
                            }
                            VaultWatchHint::NeedsReconcile { vault_id, reason } => {
                                info!(vault_id = %vault_id, %reason, "scheduling watcher reconcile scan");
                                index.mark_vault_stale(vault_id);
                                debounced_reconciles.insert(vault_id);
                            }
                        }
                        if debounced_paths.len() >= 64 {
                            flush_deadline = Some(tokio::time::Instant::now());
                        } else {
                            flush_deadline = Some(tokio::time::Instant::now() + WATCHER_DEBOUNCE);
                        }
                    }
                    IndexEvent::ScanVault { vault_id } => {
                        let cancel = replace_vault_cancel_token(&vault_cancels, vault_id);
                        spawn_scan_job(Arc::clone(&index), Arc::clone(&sem), vault_id, cancel);
                    }
                    IndexEvent::RebuildVault { vault_id, reply } => {
                        debounced_reconciles.remove(&vault_id);
                        debounced_paths.retain(|(vid, _)| *vid != vault_id);
                        let cancel = replace_vault_cancel_token(&vault_cancels, vault_id);
                        let idx = Arc::clone(&index);
                        let permit_sem = Arc::clone(&sem);
                        tokio::spawn(async move {
                            let Ok(_permit) = permit_sem.acquire_owned().await else {
                                let _ = reply.send(Err(CoreError::new(
                                    ErrorCode::Cancelled,
                                    "indexer shutting down",
                                )));
                                return;
                            };
                            let res = tokio::task::spawn_blocking(move || {
                                idx.rebuild_vault_index(vault_id, &cancel)
                            })
                            .await
                            .map_err(|err| {
                                CoreError::new(
                                    ErrorCode::Internal,
                                    format!("index rebuild worker panicked: {err}"),
                                )
                            })
                            .and_then(|inner| inner);
                            let _ = reply.send(res);
                        });
                    }
                }
            }

            // Priority 3: Debounced watcher flush.
            _ = sleep_fut => {
                flush_deadline = None;
                if overflow_reconcile.swap(false, Ordering::SeqCst)
                    && let Ok(vset) = watched_vaults.lock()
                {
                    for &vid in vset.iter() {
                        debounced_reconciles.insert(vid);
                    }
                }

                for vault_id in debounced_reconciles.drain() {
                    debounced_paths.retain(|(vid, _)| *vid != vault_id);
                    let cancel = replace_vault_cancel_token(&vault_cancels, vault_id);
                    spawn_scan_job(Arc::clone(&index), Arc::clone(&sem), vault_id, cancel);
                }

                for (vault_id, rel_path) in debounced_paths.drain() {
                    spawn_single_path_job(Arc::clone(&index), Arc::clone(&sem), vault_id, rel_path);
                }
            }
        }
    }
}

fn spawn_single_path_job(
    index: Arc<LocalVaultIndex>,
    sem: Arc<Semaphore>,
    vault_id: VaultId,
    relative_path: String,
) {
    tokio::spawn(async move {
        let Ok(_permit) = sem.acquire_owned().await else {
            return;
        };
        let path_for_log = relative_path.clone();
        let res =
            tokio::task::spawn_blocking(move || index.index_single_path(vault_id, &relative_path))
                .await;
        match res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                warn!(
                    vault_id = %vault_id,
                    path = %path_for_log,
                    error = %err,
                    "incremental single-path indexing failed (non-fatal to saved files)"
                );
            }
            Err(err) => {
                warn!(error = %err, "single-path index task join failure");
            }
        }
    });
}

fn spawn_scan_job(
    index: Arc<LocalVaultIndex>,
    sem: Arc<Semaphore>,
    vault_id: VaultId,
    cancel: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        let Ok(_permit) = sem.acquire_owned().await else {
            return;
        };
        let res =
            tokio::task::spawn_blocking(move || index.scan_vault_incremental(vault_id, &cancel))
                .await;
        match res {
            Ok(Ok(_)) => {}
            Ok(Err(err)) if err.code == ErrorCode::Cancelled => {
                info!(vault_id = %vault_id, "background incremental scan superseded/cancelled");
            }
            Ok(Err(err)) => {
                warn!(vault_id = %vault_id, error = %err, "background incremental scan failed");
            }
            Err(err) => {
                warn!(error = %err, "background scan task join failure");
            }
        }
    });
}

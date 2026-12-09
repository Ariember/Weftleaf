//! Bounded priority background indexer and watcher coordinator for `weftleafd`
//! (spec sections 11.2, 11.3, 20.1–20.3).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tracing::{info, warn};
use weftleaf_core::{
    CoreError, ErrorCode, IndexRebuildReport, IndexState, VaultId, VaultIndexPort,
};
use weftleaf_storage::{LocalVaultIndex, VaultFileKind, VaultWatchHint, VaultWatcherManager};

const WATCHER_DEBOUNCE: Duration = Duration::from_millis(220);
const MAX_CONCURRENT_INDEX_JOBS: usize = 2;

enum IndexEvent {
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
    hi_pending: Arc<Mutex<HashSet<(VaultId, String)>>>,
    ev_tx: mpsc::Sender<IndexEvent>,
    overflow_reconcile: Arc<AtomicBool>,
    index_jobs: Arc<Semaphore>,
    watched_vaults: Arc<Mutex<HashSet<VaultId>>>,
    vault_cancels: Arc<Mutex<HashMap<VaultId, Arc<AtomicBool>>>>,
}

impl IndexerCoordinator {
    #[allow(dead_code)]
    pub fn start(index: Arc<LocalVaultIndex>, shutdown_rx: watch::Receiver<bool>) -> Arc<Self> {
        Self::start_with_watch_forwarder(index, shutdown_rx, None)
    }

    pub fn start_with_watch_forwarder(
        index: Arc<LocalVaultIndex>,
        shutdown_rx: watch::Receiver<bool>,
        watch_forwarder: Option<mpsc::Sender<VaultWatchHint>>,
    ) -> Arc<Self> {
        let (hi_tx, hi_rx) = mpsc::channel::<(VaultId, String)>(256);
        let hi_pending = Arc::new(Mutex::new(HashSet::new()));
        let (ev_tx, ev_rx) = mpsc::channel::<IndexEvent>(512);
        let overflow_reconcile = Arc::new(AtomicBool::new(false));
        let watched_vaults = Arc::new(Mutex::new(HashSet::new()));
        let vault_cancels: Arc<Mutex<HashMap<VaultId, Arc<AtomicBool>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let watch_tx = ev_tx.clone();
        let watch_overflow = Arc::clone(&overflow_reconcile);
        let watcher = match VaultWatcherManager::new(move |hint| {
            if let Some(forwarder) = &watch_forwarder {
                let _ = forwarder.try_send(hint.clone());
            }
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
            hi_pending: Arc::clone(&hi_pending),
            ev_tx,
            overflow_reconcile: Arc::clone(&overflow_reconcile),
            index_jobs: Arc::new(Semaphore::new(MAX_CONCURRENT_INDEX_JOBS)),
            watched_vaults: Arc::clone(&watched_vaults),
            vault_cancels: Arc::clone(&vault_cancels),
        });

        tokio::spawn(run_coordinator_loop(
            Arc::clone(&coordinator),
            hi_rx,
            ev_rx,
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
        if let Err(err) = self.trigger_scan(vault_id) {
            self.overflow_reconcile.store(true, Ordering::SeqCst);
            warn!(vault_id = %vault_id, error = %err, "unable to queue startup index scan");
        }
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
    pub fn enqueue_high_priority_path(
        &self,
        vault_id: VaultId,
        relative_path: String,
    ) -> IndexState {
        self.index.mark_vault_stale(vault_id);
        let Ok(mut pending) = self.hi_pending.lock() else {
            return IndexState::Unavailable;
        };
        let key = (vault_id, relative_path);
        if !pending.insert(key.clone()) {
            return IndexState::Indexing;
        }
        match self.hi_tx.try_send(key.clone()) {
            Ok(()) => IndexState::Indexing,
            Err(err) => {
                pending.remove(&key);
                self.overflow_reconcile.store(true, Ordering::SeqCst);
                warn!(vault_id = %vault_id, error = %err, "unable to queue priority index path");
                match err {
                    mpsc::error::TrySendError::Full(_) => IndexState::Stale,
                    mpsc::error::TrySendError::Closed(_) => IndexState::Unavailable,
                }
            }
        }
    }

    /// Resolves `source_id` to its vault-relative path and enqueues immediate reindexing.
    pub fn enqueue_high_priority_source(
        &self,
        vault_id: VaultId,
        source_id: weftleaf_core::SourceId,
    ) -> IndexState {
        self.index.mark_vault_stale(vault_id);
        match self.index.source_relative_path(vault_id, source_id) {
            Ok(relative_path) => self.enqueue_high_priority_path(vault_id, relative_path),
            Err(err) => {
                warn!(
                    vault_id = %vault_id,
                    source_id = %source_id,
                    error = %err,
                    "unable to resolve saved source for indexing"
                );
                IndexState::Stale
            }
        }
    }

    pub fn trigger_scan(&self, vault_id: VaultId) -> Result<(), CoreError> {
        self.ev_tx
            .try_send(IndexEvent::ScanVault { vault_id })
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => {
                    CoreError::new(ErrorCode::Busy, "indexer queue is full; retry the scan")
                }
                mpsc::error::TrySendError::Closed(_) => CoreError::new(
                    ErrorCode::IndexUnavailable,
                    "indexer coordinator is shutting down",
                ),
            })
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
    coordinator: Arc<IndexerCoordinator>,
    mut hi_rx: mpsc::Receiver<(VaultId, String)>,
    mut ev_rx: mpsc::Receiver<IndexEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let index = Arc::clone(&coordinator.index);
    let sem = Arc::clone(&coordinator.index_jobs);
    let vault_cancels = &coordinator.vault_cancels;
    let mut next_priority_path: Option<(VaultId, String)> = None;
    let mut debounced_paths: HashSet<(VaultId, String)> = HashSet::new();
    let mut debounced_reconciles: HashSet<VaultId> = HashSet::new();
    let mut flush_deadline: Option<tokio::time::Instant> = None;

    loop {
        if coordinator.overflow_reconcile.swap(false, Ordering::SeqCst)
            && let Ok(vset) = coordinator.watched_vaults.lock()
        {
            debounced_reconciles.extend(vset.iter().copied());
            flush_deadline = Some(tokio::time::Instant::now());
        }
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
            Ok(permit) = Arc::clone(&sem).acquire_owned(), if next_priority_path.is_some() => {
                let Some((vault_id, rel_path)) = next_priority_path.take() else {
                    continue;
                };
                if let Ok(mut pending) = coordinator.hi_pending.lock() {
                    pending.remove(&(vault_id, rel_path.clone()));
                }
                debounced_paths.remove(&(vault_id, rel_path.clone()));
                let index = Arc::clone(&index);
                tokio::spawn(async move {
                    let _permit = permit;
                    run_single_path_job(index, vault_id, rel_path).await;
                });
            }

            Some(path) = hi_rx.recv(), if next_priority_path.is_none() => {
                next_priority_path = Some(path);
            }

            // Priority 2: Explicit scans, rebuilds, and watcher hints.
            Some(ev) = ev_rx.recv() => {
                match ev {
                    IndexEvent::WatchHint(hint) => {
                        let mut queued_for_index = false;
                        match hint {
                            VaultWatchHint::PathChanged {
                                vault_id,
                                relative_path,
                                kind,
                            } => {
                                if kind == VaultFileKind::Markdown {
                                    index.mark_vault_stale(vault_id);
                                    debounced_paths.insert((vault_id, relative_path));
                                    queued_for_index = true;
                                }
                            }
                            VaultWatchHint::NeedsReconcile { vault_id, reason } => {
                                info!(vault_id = %vault_id, %reason, "scheduling watcher reconcile scan");
                                index.mark_vault_stale(vault_id);
                                debounced_reconciles.insert(vault_id);
                                queued_for_index = true;
                            }
                        }
                        if queued_for_index {
                            if debounced_paths.len() >= 64 {
                                flush_deadline = Some(tokio::time::Instant::now());
                            } else {
                                flush_deadline =
                                    Some(tokio::time::Instant::now() + WATCHER_DEBOUNCE);
                            }
                        }
                    }
                    IndexEvent::ScanVault { vault_id } => {
                        let cancel = replace_vault_cancel_token(vault_cancels, vault_id);
                        spawn_scan_job(Arc::clone(&index), Arc::clone(&sem), vault_id, cancel);
                    }
                    IndexEvent::RebuildVault { vault_id, reply } => {
                        debounced_reconciles.remove(&vault_id);
                        debounced_paths.retain(|(vid, _)| *vid != vault_id);
                        let cancel = replace_vault_cancel_token(vault_cancels, vault_id);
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
                for vault_id in debounced_reconciles.drain() {
                    debounced_paths.retain(|(vid, _)| *vid != vault_id);
                    let cancel = replace_vault_cancel_token(vault_cancels, vault_id);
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
        run_single_path_job(index, vault_id, relative_path).await;
    });
}

async fn run_single_path_job(
    index: Arc<LocalVaultIndex>,
    vault_id: VaultId,
    relative_path: String,
) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AuthContext, DaemonState, Envelope, MessagePayload, ServiceRequest, ServiceResponse,
    };
    use weftleaf_core::{RequestId, VaultStoragePort};
    use weftleaf_protocol::ProfilePaths;
    use weftleaf_storage::{LocalMemoryService, LocalVaultStorage};

    struct CoordinatorFixture {
        tmp: tempfile::TempDir,
        storage: Arc<LocalVaultStorage>,
        coordinator: Arc<IndexerCoordinator>,
        hi_rx: mpsc::Receiver<(VaultId, String)>,
        ev_rx: mpsc::Receiver<IndexEvent>,
    }

    fn setup_coordinator() -> CoordinatorFixture {
        let tmp = tempfile::tempdir().unwrap();
        let storage = Arc::new(
            LocalVaultStorage::open(
                &tmp.path().join("state.sqlite"),
                tmp.path().join("config.toml"),
            )
            .unwrap(),
        );
        let index = Arc::new(
            LocalVaultIndex::open(storage.state_db(), &tmp.path().join("index.sqlite")).unwrap(),
        );
        let (hi_tx, hi_rx) = mpsc::channel(2);
        let (ev_tx, ev_rx) = mpsc::channel(1);
        let coordinator = Arc::new(IndexerCoordinator {
            index,
            watcher: None,
            hi_tx,
            hi_pending: Arc::new(Mutex::new(HashSet::new())),
            ev_tx,
            overflow_reconcile: Arc::new(AtomicBool::new(false)),
            index_jobs: Arc::new(Semaphore::new(MAX_CONCURRENT_INDEX_JOBS)),
            watched_vaults: Arc::new(Mutex::new(HashSet::new())),
            vault_cancels: Arc::new(Mutex::new(HashMap::new())),
        });
        CoordinatorFixture {
            tmp,
            storage,
            coordinator,
            hi_rx,
            ev_rx,
        }
    }

    #[tokio::test]
    async fn manual_scan_response_reflects_queue_acceptance() {
        let CoordinatorFixture {
            tmp,
            storage,
            coordinator,
            mut ev_rx,
            ..
        } = setup_coordinator();
        let profile = ProfilePaths::resolve(Some(tmp.path())).unwrap();
        let memory = Arc::new(LocalMemoryService::new(
            Arc::clone(&storage),
            Some(Arc::clone(&coordinator.index)),
        ));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (tray_tx, _) = mpsc::unbounded_channel();
        let activity_notify = Arc::new(tokio::sync::Notify::new());
        let sync = crate::sync_worker::SyncCoordinator::start(
            Arc::clone(&storage),
            profile.clone(),
            Some(Arc::clone(&coordinator)),
            None,
            shutdown_rx.clone(),
            Arc::clone(&activity_notify),
        );
        let webdav = crate::webdav_worker::WebDavSyncCoordinator::start(
            Arc::clone(&storage),
            profile.clone(),
            Some(Arc::clone(&coordinator)),
            shutdown_rx.clone(),
            Arc::clone(&activity_notify),
        );
        let backup = crate::backup_worker::BackupCoordinator::start(
            Arc::clone(&storage),
            profile.clone(),
            Some(Arc::clone(&coordinator)),
            shutdown_rx,
            Arc::clone(&activity_notify),
        );
        let storage_port: Arc<dyn weftleaf_core::VaultStoragePort> = storage.clone();
        let state = Arc::new(DaemonState::new(
            profile,
            storage,
            storage_port,
            memory,
            Some(coordinator),
            sync,
            webdav,
            backup,
            None,
            0,
            false,
            true,
            tray_tx,
            shutdown_tx,
            activity_notify,
        ));
        let vault_id = VaultId::new();
        for expected in [
            None,
            Some(ErrorCode::Busy),
            Some(ErrorCode::IndexUnavailable),
        ] {
            if expected == Some(ErrorCode::IndexUnavailable) {
                ev_rx.close();
            }
            let request_id = RequestId::new();
            let (reply, _) = crate::handle_envelope(
                Arc::clone(&state),
                AuthContext::DesktopAdmin,
                Envelope::new(
                    request_id,
                    MessagePayload::Request(ServiceRequest::TriggerIndexScan { vault_id }),
                ),
            )
            .await;
            assert_eq!(reply.request_id, request_id);
            match (expected, reply.payload) {
                (
                    None,
                    MessagePayload::Response(ServiceResponse::IndexScanQueued { vault_id: queued }),
                ) => assert_eq!(queued, vault_id),
                (Some(code), MessagePayload::Error(err)) => assert_eq!(err.code, code),
                other => panic!("unexpected scan reply: {other:?}"),
            }
        }
        assert!(
            matches!(ev_rx.try_recv(), Ok(IndexEvent::ScanVault { vault_id: queued }) if queued == vault_id)
        );
        assert!(ev_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn saved_sources_use_bounded_coalesced_priority_paths() {
        let CoordinatorFixture {
            tmp,
            storage,
            coordinator,
            mut hi_rx,
            ..
        } = setup_coordinator();
        let vault_dir = tmp.path().join("vault");
        std::fs::create_dir(&vault_dir).unwrap();
        std::fs::write(vault_dir.join("old.md"), "saved content").unwrap();
        let vault = storage.open_vault(&vault_dir).unwrap();
        let doc = storage.open_document(vault.vault_id, "old.md").unwrap();
        std::fs::rename(vault_dir.join("old.md"), vault_dir.join("current.md")).unwrap();
        storage
            .state_db()
            .rename_source_path(vault.vault_id, doc.source_id, "current.md", &doc.revision)
            .unwrap();

        for _ in 0..10 {
            assert_eq!(
                coordinator.enqueue_high_priority_source(vault.vault_id, doc.source_id),
                IndexState::Indexing
            );
        }
        assert_eq!(hi_rx.len(), 1);
        assert_eq!(
            hi_rx.try_recv().unwrap(),
            (vault.vault_id, "current.md".into())
        );
        assert_eq!(
            coordinator
                .index
                .index_status(Some(vault.vault_id))
                .unwrap()
                .indexed_sources,
            0
        );

        for path in ["second.md", "third.md"] {
            assert_eq!(
                coordinator.enqueue_high_priority_path(vault.vault_id, path.into()),
                IndexState::Indexing
            );
        }
        assert_eq!(
            coordinator.enqueue_high_priority_path(vault.vault_id, "overflow.md".into()),
            IndexState::Stale
        );
        assert!(coordinator.overflow_reconcile.load(Ordering::SeqCst));
        assert_eq!(hi_rx.len(), 2);
        hi_rx.close();
        assert_eq!(
            coordinator.enqueue_high_priority_path(vault.vault_id, "closed.md".into()),
            IndexState::Unavailable
        );
    }

    #[tokio::test]
    async fn priority_paths_wait_for_shared_index_permits() {
        let CoordinatorFixture {
            tmp,
            storage,
            coordinator,
            hi_rx,
            ev_rx,
        } = setup_coordinator();
        let vault_dir = tmp.path().join("vault");
        std::fs::create_dir(&vault_dir).unwrap();
        std::fs::write(vault_dir.join("note.md"), "saved content").unwrap();
        let vault = storage.open_vault(&vault_dir).unwrap();
        let doc = storage.open_document(vault.vault_id, "note.md").unwrap();
        let sem = Arc::clone(&coordinator.index_jobs);
        let occupied = Arc::clone(&sem)
            .acquire_many_owned(MAX_CONCURRENT_INDEX_JOBS as u32)
            .await
            .unwrap();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        for _ in 0..10 {
            coordinator.enqueue_high_priority_source(vault.vault_id, doc.source_id);
        }
        let worker = tokio::spawn(run_coordinator_loop(
            Arc::clone(&coordinator),
            hi_rx,
            ev_rx,
            shutdown_rx,
        ));
        tokio::task::yield_now().await;
        assert_eq!(coordinator.hi_pending.lock().unwrap().len(), 1);
        assert_eq!(
            coordinator
                .index
                .index_status(Some(vault.vault_id))
                .unwrap()
                .indexed_sources,
            0
        );

        drop(occupied);
        tokio::time::timeout(Duration::from_secs(5), async {
            while coordinator
                .index
                .index_status(Some(vault.vault_id))
                .unwrap()
                .indexed_sources
                == 0
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            coordinator
                .index
                .index_status(Some(vault.vault_id))
                .unwrap()
                .generation
                .value(),
            1
        );
        assert!(coordinator.hi_pending.lock().unwrap().is_empty());
        shutdown_tx.send(true).unwrap();
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn tray_quit_timeout_keeps_daemon_available_for_windows_and_saves() {
        let CoordinatorFixture {
            tmp,
            storage,
            coordinator,
            ..
        } = setup_coordinator();
        let memory = Arc::new(LocalMemoryService::new(
            Arc::clone(&storage),
            Some(Arc::clone(&coordinator.index)),
        ));
        let profile = ProfilePaths::resolve(Some(tmp.path())).unwrap();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (tray_tx, _) = mpsc::unbounded_channel();
        let activity_notify = Arc::new(tokio::sync::Notify::new());
        let sync = crate::sync_worker::SyncCoordinator::start(
            Arc::clone(&storage),
            profile.clone(),
            Some(Arc::clone(&coordinator)),
            None,
            shutdown_rx.clone(),
            Arc::clone(&activity_notify),
        );
        let webdav = crate::webdav_worker::WebDavSyncCoordinator::start(
            Arc::clone(&storage),
            profile.clone(),
            Some(Arc::clone(&coordinator)),
            shutdown_rx.clone(),
            Arc::clone(&activity_notify),
        );
        let backup = crate::backup_worker::BackupCoordinator::start(
            Arc::clone(&storage),
            profile.clone(),
            Some(Arc::clone(&coordinator)),
            shutdown_rx.clone(),
            Arc::clone(&activity_notify),
        );
        let storage_port: Arc<dyn weftleaf_core::VaultStoragePort> = storage.clone();
        let state = Arc::new(DaemonState::new(
            profile,
            storage,
            storage_port,
            memory,
            Some(coordinator),
            sync,
            webdav,
            backup,
            None,
            0,
            false,
            true,
            tray_tx,
            shutdown_tx,
            activity_notify,
        ));
        for (open_window, pending_operations) in [(true, 0), (false, 1), (true, 1)] {
            state.desktop_clients.lock().unwrap().clear();
            if open_window {
                state.desktop_clients.lock().unwrap().insert(1, 123);
            }
            state
                .pending_operations
                .store(pending_operations, Ordering::SeqCst);
            state.shutting_down.store(true, Ordering::SeqCst);
            state.finish_tray_quit(std::time::Instant::now()).await;
            assert!(!state.shutting_down.load(Ordering::SeqCst));
            assert!(!*shutdown_rx.borrow());
            let (response, _) = crate::handle_envelope(
                Arc::clone(&state),
                AuthContext::DesktopAdmin,
                Envelope::new(
                    RequestId::new(),
                    MessagePayload::Request(ServiceRequest::Health),
                ),
            )
            .await;
            assert!(matches!(
                response.payload,
                MessagePayload::Response(ServiceResponse::Health(_))
            ));
        }
        state.desktop_clients.lock().unwrap().clear();
        state.pending_operations.store(0, Ordering::SeqCst);
        state.shutting_down.store(true, Ordering::SeqCst);
        state.finish_tray_quit(std::time::Instant::now()).await;
        assert!(*shutdown_rx.borrow());
    }
}

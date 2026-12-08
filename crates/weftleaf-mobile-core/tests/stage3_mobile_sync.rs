//! Stage 3 end-to-end integration tests: `weftleaf-mobile-core` <-> live `weftleaf-server`.
//!
//! Covers:
//! 1. Pairing QR validation, HTTPS-by-default guard, server_id verification, and zero-token-in-SQLite invariant.
//! 2. Bootstrap + bidirectional sync preserving UTF-8 BOM + CRLF Chinese notes and immediate offline FTS5 search.
//! 3. M1 Golden Test: offline edit -> simulated process kill -> restart -> Keystore token injection -> single commit.
//! 4. Lazy 0 B attachment sync -> Range partial/resumed download -> cache eviction never infers remote delete -> pin offline.
//! 5. 401 token revocation preserves local quick notes & outbox, conflict preview/resolution, and safe unbind.

use std::path::PathBuf;
use std::sync::Arc;

use tempfile::TempDir;
use tokio::net::TcpListener;
use uuid::Uuid;
use weftleaf_core::{SourceRevision, VaultId};
use weftleaf_mobile_core::{
    AttachmentStateDto, AttachmentSyncPolicyDto, BindVaultSyncInput, ConflictResolutionDto,
    CreateDocumentInput, DownloadAttachmentInput, LineEndingDto, MobileEngine, MobileEngineConfig,
    MobileError, PairDeviceInput, QuickNoteInput, ResolveConflictInput, RunSyncPassInput,
    SaveDocumentInput, SaveDocumentResult, SearchVaultRequest, SyncBadgeDto, SyncStateDto,
    SyncTriggerDto, TextEncodingDto, UnbindVaultSyncInput, UnpinAttachmentInput,
};
use weftleaf_server::{AppState, BlobStore, LocalBlobStore, ServerDb, build_router};
use weftleaf_sync::{PAIRING_QR_VERSION, PairingQrPayload};

struct TestServer {
    _dir: TempDir,
    base_url: String,
    db: Arc<ServerDb>,
    app_state: AppState,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    server_task: Option<tokio::task::JoinHandle<()>>,
}

impl TestServer {
    async fn start() -> Self {
        let dir = TempDir::new().expect("temp server dir");
        let data_dir = dir.path().to_path_buf();
        let db = Arc::new(ServerDb::open(&data_dir).expect("open server db"));
        let blobs = Arc::new(LocalBlobStore::new(&data_dir).expect("open blob store"));
        let state = AppState::new(Arc::clone(&db), Arc::clone(&blobs) as Arc<dyn BlobStore>);
        let app_state = state.clone();
        let app = build_router(state);

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp");
        let addr = listener.local_addr().expect("local addr");
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();

        let shutdown_state = app_state.clone();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.await;
                    shutdown_state.close_event_channels();
                })
                .await;
        });

        Self {
            _dir: dir,
            base_url: format!("http://{addr}"),
            db,
            app_state,
            shutdown_tx: Some(tx),
            server_task: Some(server_task),
        }
    }

    fn create_vault_and_pair_code(&self, display_name: &str) -> (VaultId, String, String) {
        let vault = self
            .db
            .create_vault(display_name)
            .expect("create remote vault");
        let issued = self
            .db
            .create_pairing_code(vec![vault.vault_id], 600)
            .expect("create pairing code");
        (vault.vault_id, self.db.server_id().to_string(), issued.code)
    }

    fn issue_pair_code_for(&self, vault_id: VaultId) -> String {
        self.db
            .create_pairing_code(vec![vault_id], 600)
            .expect("create pairing code")
            .code
    }

    async fn stop(mut self) {
        self.app_state.close_event_channels();
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.server_task.take() {
            let _ = handle.await;
        }
        drop(self.app_state);
        drop(self.db);
    }
}

struct MobileSandbox {
    _root: TempDir,
    files_dir: PathBuf,
    cache_dir: PathBuf,
}

impl MobileSandbox {
    fn new() -> Self {
        let root = TempDir::new().expect("mobile tempdir");
        let files_dir = root.path().join("files");
        let cache_dir = root.path().join("cache");
        Self {
            _root: root,
            files_dir,
            cache_dir,
        }
    }

    fn open_engine(&self) -> Arc<MobileEngine> {
        MobileEngine::open(MobileEngineConfig {
            persistent_files_dir: self.files_dir.to_string_lossy().into_owned(),
            evictable_cache_dir: self.cache_dir.to_string_lossy().into_owned(),
            tokio_worker_threads: 2,
            tokio_max_blocking_threads: 4,
            event_throttle_ms: 150,
        })
        .expect("open mobile engine")
    }
}

fn pair_and_bind(
    engine: &MobileEngine,
    local_vault_id: &str,
    server_url: &str,
    server_id: &str,
    code: &str,
    device_name: &str,
) -> (String, String) {
    let outcome = engine
        .pair_device(PairDeviceInput {
            server_url: server_url.to_string(),
            pairing_code: code.to_string(),
            expected_server_id: Some(server_id.to_string()),
            device_name: device_name.to_string(),
            allow_insecure_http: true,
        })
        .expect("pair device");
    let remote = outcome.vaults.first().expect("at least one remote vault");
    engine
        .bind_vault_sync(BindVaultSyncInput {
            vault_id: local_vault_id.to_string(),
            server_url: outcome.server_url.clone(),
            server_id: outcome.server_id.clone(),
            remote_vault_id: remote.vault_id.clone(),
            device_id: outcome.device_id.clone(),
            enc_mode: remote.enc_mode.clone(),
            device_token: outcome.device_token.clone(),
            allow_insecure_http: true,
        })
        .expect("bind vault sync");
    (outcome.device_id, outcome.device_token)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pair_security_guards_and_bidirectional_cjk_bom_crlf_sync() {
    let server = TestServer::start().await;
    let (remote_vid, server_id, code_a) = server.create_vault_and_pair_code("笺织主库");
    let code_b = server.issue_pair_code_for(remote_vid);

    let sb_a = MobileSandbox::new();
    let sb_b = MobileSandbox::new();
    let engine_a = sb_a.open_engine();
    let engine_b = sb_b.open_engine();

    let vault_a = engine_a
        .create_local_vault("DesktopPeer".to_string())
        .expect("vault a");
    let vault_b = engine_b
        .create_local_vault("AndroidPhone".to_string())
        .expect("vault b");

    // 1. Parse QR JSON payload.
    let qr_json = serde_json::to_string(&PairingQrPayload {
        v: PAIRING_QR_VERSION,
        server_url: server.base_url.clone(),
        server_id: server_id.clone(),
        code: code_a.clone(),
    })
    .unwrap();
    let parsed_qr = engine_a.parse_pairing_qr(qr_json).expect("parse qr");
    assert_eq!(parsed_qr.server_id, server_id);
    assert_eq!(parsed_qr.code, code_a);

    // 2. HTTPS-by-default guard rejects plain HTTP unless explicitly opted in.
    let http_err = engine_a
        .pair_device(PairDeviceInput {
            server_url: server.base_url.clone(),
            pairing_code: code_a.clone(),
            expected_server_id: Some(server_id.clone()),
            device_name: "PeerA".to_string(),
            allow_insecure_http: false,
        })
        .unwrap_err();
    assert!(matches!(http_err, MobileError::PermissionDenied { .. }));

    // 3. Wrong expected_server_id is rejected before binding.
    let mismatch_code = server.issue_pair_code_for(remote_vid);
    let mismatch_err = engine_a
        .pair_device(PairDeviceInput {
            server_url: server.base_url.clone(),
            pairing_code: mismatch_code,
            expected_server_id: Some("srv_wrong_identity".to_string()),
            device_name: "PeerA".to_string(),
            allow_insecure_http: true,
        })
        .unwrap_err();
    assert!(matches!(mismatch_err, MobileError::PermissionDenied { .. }));

    // 4. Pair both peers cleanly.
    let (_dev_a, token_a) = pair_and_bind(
        &engine_a,
        &vault_a.vault_id,
        &server.base_url,
        &server_id,
        &code_a,
        "PeerA",
    );
    let (_dev_b, token_b) = pair_and_bind(
        &engine_b,
        &vault_b.vault_id,
        &server.base_url,
        &server_id,
        &code_b,
        "AndroidPixel",
    );

    // Verify bearer token is NEVER written into `state.sqlite`!
    let state_bytes_b = std::fs::read(sb_b.files_dir.join("profile").join("state.sqlite"))
        .expect("read state.sqlite");
    assert!(
        !state_bytes_b
            .windows(token_b.len())
            .any(|w| w == token_b.as_bytes()),
        "device_token must stay strictly in memory/Keystore and never touch state.sqlite"
    );
    assert!(!token_a.is_empty());
    assert!(matches!(
        engine_b.open_sync_events(vault_b.vault_id.clone(), false),
        Err(MobileError::PermissionDenied { .. })
    ));
    let events = engine_b
        .open_sync_events(vault_b.vault_id.clone(), true)
        .unwrap();

    // 5. Peer A writes a UTF-8 BOM + CRLF Chinese note and syncs up.
    let raw_bom_crlf = b"\xEF\xBB\xBF# \xE7\xAC\xBA\xE7\xBB\x87\xE4\xBA\x91\xE5\x90\x8C\xE6\xAD\xA5\r\n\r\n\xE7\xAC\xAC\xE4\xB8\x80\xE8\xA1\x8C\xE4\xB8\xAD\xE6\x96\x87\xE5\x86\x85\xE5\xAE\xB9\r\n";
    let note_a_abs = PathBuf::from(&vault_a.root_path).join("notes/笺织同步.md");
    std::fs::create_dir_all(note_a_abs.parent().unwrap()).unwrap();
    std::fs::write(&note_a_abs, raw_bom_crlf).unwrap();

    let rep_a = engine_a
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_a.vault_id.clone(),
                trigger: Some(SyncTriggerDto::Manual),
                deadline_ms: Some(15_000),
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("sync pass a");
    assert!(rep_a.bootstrapped);
    assert_eq!(rep_a.pushed_commits, 1);
    let change = tokio::time::timeout(std::time::Duration::from_secs(3), events.next_change())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(change.latest_cursor, rep_a.applied_cursor);
    drop(events);

    // 6. Peer B bootstraps & pulls, automatically indexes FTS5, and preserves BOM+CRLF byte-for-byte.
    let rep_b = engine_b
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_b.vault_id.clone(),
                trigger: Some(SyncTriggerDto::Foreground),
                deadline_ms: Some(15_000),
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("sync pass b");
    assert!(rep_b.bootstrapped);
    assert!(rep_b.indexed_after_pull);
    assert_eq!(rep_b.status.state, SyncStateDto::Idle);

    let note_b_abs = PathBuf::from(&vault_b.root_path).join("notes/笺织同步.md");
    assert_eq!(
        std::fs::read(&note_b_abs).expect("read pulled note"),
        raw_bom_crlf
    );

    let doc_b = engine_b
        .open_document(vault_b.vault_id.clone(), "notes/笺织同步.md".to_string())
        .expect("open pulled doc");
    assert!(doc_b.encoding.has_utf8_bom);
    assert_eq!(doc_b.encoding.line_ending, LineEndingDto::Crlf);
    assert_eq!(doc_b.sync_badge, SyncBadgeDto::Synced);

    // Immediately searchable offline via CJK FTS5 without manual rebuild!
    let search_hits = engine_b
        .search_vault(SearchVaultRequest {
            vault_id: vault_b.vault_id.clone(),
            query: "笺织".to_string(),
            tag_filter: None,
            limit: Some(10),
            cursor: None,
        })
        .expect("fts5 search");
    assert_eq!(search_hits.hits.len(), 1);
    assert_eq!(search_hits.hits[0].relative_path, "notes/笺织同步.md");

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_m1_offline_edit_kill_restart_commits_exactly_once() {
    let server = TestServer::start().await;
    let (remote_vid, server_id, code_a) = server.create_vault_and_pair_code("M1黄金验收库");
    let code_b = server.issue_pair_code_for(remote_vid);

    let sb_phone = MobileSandbox::new();
    let sb_desktop = MobileSandbox::new();

    // Initial pair & baseline sync.
    let phone_vault_id;
    let phone_token;
    let doc_source_id;
    {
        let phone = sb_phone.open_engine();
        let vault = phone
            .create_local_vault("PhoneVault".to_string())
            .expect("phone vault");
        phone_vault_id = vault.vault_id.clone();
        let (_dev, tok) = pair_and_bind(
            &phone,
            &phone_vault_id,
            &server.base_url,
            &server_id,
            &code_a,
            "AndroidPhone",
        );
        phone_token = tok;

        let created = phone
            .create_document(CreateDocumentInput {
                vault_id: phone_vault_id.clone(),
                target_path: "notes/黄金测试.md".to_string(),
                initial_text: "# 黄金测试\n\n初始版本".to_string(),
                operation_id: Some(Uuid::new_v4().to_string()),
                auto_rename_on_conflict: false,
            })
            .expect("create doc");
        doc_source_id = created.source_id.clone();
        assert_eq!(created.sync_badge, SyncBadgeDto::PendingSync);

        let first_sync = phone
            .run_sync_pass(
                RunSyncPassInput {
                    vault_id: phone_vault_id.clone(),
                    trigger: Some(SyncTriggerDto::AfterSave),
                    deadline_ms: None,
                    attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                    allow_insecure_http: true,
                },
                None,
            )
            .expect("initial sync");
        assert_eq!(first_sync.pushed_commits, 1);

        let opened = phone
            .read_document(phone_vault_id.clone(), doc_source_id.clone())
            .expect("read synced doc");
        assert_eq!(opened.sync_badge, SyncBadgeDto::Synced);

        // Phone goes OFFLINE and edits the Chinese note with explicit BOM + CRLF preservation.
        let offline_op = Uuid::new_v4().to_string();
        let save_res = phone
            .save_document(SaveDocumentInput {
                vault_id: phone_vault_id.clone(),
                source_id: doc_source_id.clone(),
                expected_revision: opened.revision.clone(),
                new_text: "# 黄金测试\n\n断网编辑后的中文段落\n".to_string(),
                encoding: TextEncodingDto {
                    has_utf8_bom: true,
                    line_ending: LineEndingDto::Crlf,
                    trailing_newline: true,
                },
                operation_id: Some(offline_op),
                line_ending_override: None,
                sync_filename_with_title: false,
            })
            .expect("offline save");
        match save_res {
            SaveDocumentResult::Saved { sync_badge, .. } => {
                assert_eq!(sync_badge, SyncBadgeDto::PendingSync);
            }
            other => panic!("expected Saved, got {other:?}"),
        }

        let st_offline = phone
            .get_sync_status(phone_vault_id.clone())
            .expect("offline status");
        assert_eq!(st_offline.pending_outbox_count, 1);

        // Simulate abrupt Android process kill (drop engine without syncing).
    }

    // Restart MobileEngine on the exact same persistent sandbox.
    let phone_restarted = sb_phone.open_engine();

    // Before Kotlin injects the Keystore token, engine reports AuthRequired and preserves outbox!
    let pre_auth_status = phone_restarted
        .get_sync_status(phone_vault_id.clone())
        .expect("status before auth");
    assert_eq!(pre_auth_status.state, SyncStateDto::AuthRequired);
    assert!(!pre_auth_status.has_auth_token);
    assert_eq!(pre_auth_status.pending_outbox_count, 1);

    let unauth_err = phone_restarted
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: phone_vault_id.clone(),
                trigger: Some(SyncTriggerDto::BackgroundWork),
                deadline_ms: Some(10_000),
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .unwrap_err();
    assert!(matches!(unauth_err, MobileError::Unauthorized { .. }));

    // Kotlin unlocks Android Keystore and injects token into memory.
    phone_restarted
        .configure_vault_auth(phone_vault_id.clone(), phone_token)
        .expect("configure auth");

    // WorkManager runs sync pass -> commits exactly once!
    let sync_after_restart = phone_restarted
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: phone_vault_id.clone(),
                trigger: Some(SyncTriggerDto::BackgroundWork),
                deadline_ms: Some(15_000),
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("sync after restart");
    assert_eq!(sync_after_restart.pushed_commits, 1);
    assert_eq!(sync_after_restart.status.pending_outbox_count, 0);

    // Repeating sync pass is a strict no-op (0 duplicate commits).
    let repeat_sync = phone_restarted
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: phone_vault_id.clone(),
                trigger: Some(SyncTriggerDto::Foreground),
                deadline_ms: Some(15_000),
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("repeat sync");
    assert_eq!(repeat_sync.pushed_commits, 0);

    // Peer (Desktop) pulls and verifies byte-for-byte BOM + CRLF Chinese content and FTS5 hit.
    let desktop = sb_desktop.open_engine();
    let d_vault = desktop
        .create_local_vault("DesktopVault".to_string())
        .expect("desktop vault");
    pair_and_bind(
        &desktop,
        &d_vault.vault_id,
        &server.base_url,
        &server_id,
        &code_b,
        "DesktopWin",
    );
    let d_sync = desktop
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: d_vault.vault_id.clone(),
                trigger: Some(SyncTriggerDto::Foreground),
                deadline_ms: Some(15_000),
                attachment_policy: Some(AttachmentSyncPolicyDto::Eager),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("desktop sync");
    assert!(d_sync.indexed_after_pull);

    let expected_raw =
        b"\xEF\xBB\xBF# \xE9\xBB\x84\xE9\x87\x91\xE6\xB5\x8B\xE8\xAF\x95\r\n\r\n\xE6\x96\xAD\xE7\xBD\x91\xE7\xBC\x96\xE8\xBE\x91\xE5\x90\x8E\xE7\x9A\x84\xE4\xB8\xAD\xE6\x96\x87\xE6\xAE\xB5\xE8\x90\xBD\r\n";
    let d_note_bytes =
        std::fs::read(PathBuf::from(&d_vault.root_path).join("notes/黄金测试.md")).unwrap();
    assert_eq!(d_note_bytes, expected_raw);

    let d_hits = desktop
        .search_vault(SearchVaultRequest {
            vault_id: d_vault.vault_id.clone(),
            query: "断网编辑".to_string(),
            tag_filter: None,
            limit: Some(10),
            cursor: None,
        })
        .expect("desktop fts5 search");
    assert_eq!(d_hits.hits.len(), 1);

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lazy_zero_byte_attachment_range_resume_and_cache_eviction_never_deletes_remote() {
    let server = TestServer::start().await;
    let (remote_vid, server_id, code_a) = server.create_vault_and_pair_code("附件懒加载库");
    let code_b = server.issue_pair_code_for(remote_vid);

    let sb_a = MobileSandbox::new();
    let sb_b = MobileSandbox::new();
    let peer_a = sb_a.open_engine();
    let mobile = sb_b.open_engine();

    let vault_a = peer_a
        .create_local_vault("DesktopA".to_string())
        .expect("vault a");
    let vault_b = mobile
        .create_local_vault("MobileB".to_string())
        .expect("vault b");
    pair_and_bind(
        &peer_a,
        &vault_a.vault_id,
        &server.base_url,
        &server_id,
        &code_a,
        "DesktopA",
    );
    pair_and_bind(
        &mobile,
        &vault_b.vault_id,
        &server.base_url,
        &server_id,
        &code_b,
        "MobileB",
    );

    // Peer A creates a note + a 64 KiB binary attachment via streaming `import_local_file`.
    let temp_src = sb_a.cache_dir.join("camera_raw.png");
    let payload: Vec<u8> = (0..65_536u32).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    std::fs::write(&temp_src, &payload).unwrap();

    let imported = peer_a
        .import_local_file(weftleaf_mobile_core::ImportLocalFileInput {
            vault_id: vault_a.vault_id.clone(),
            source_temp_path: temp_src.to_string_lossy().into_owned(),
            target_relative_path: "assets/camera_raw.png".to_string(),
            auto_rename_on_conflict: false,
        })
        .expect("import attachment");
    assert_eq!(imported.byte_len, payload.len() as u64);
    assert_eq!(
        imported.revision,
        SourceRevision::from_bytes(&payload).to_string()
    );

    peer_a
        .create_document(CreateDocumentInput {
            vault_id: vault_a.vault_id.clone(),
            target_path: "notes/with-photo.md".to_string(),
            initial_text: "# 图文笔记\n\n![](../assets/camera_raw.png)\n".to_string(),
            operation_id: None,
            auto_rename_on_conflict: false,
        })
        .expect("create doc");

    let push_a = peer_a
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_a.vault_id.clone(),
                trigger: Some(SyncTriggerDto::Manual),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Eager),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("push a");
    assert_eq!(push_a.pushed_commits, 2);

    // Mobile syncs with Lazy policy -> 0 B of binary attachment downloaded!
    let pull_b = mobile
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_b.vault_id.clone(),
                trigger: Some(SyncTriggerDto::Foreground),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("lazy pull b");
    assert_eq!(pull_b.lazy_metadata_only, 1);
    assert!(
        !PathBuf::from(&vault_b.root_path)
            .join("assets/camera_raw.png")
            .exists(),
        "lazy sync must not materialize binary attachment into vault"
    );

    let breakdown_before = mobile
        .get_storage_breakdown(Some(vault_b.vault_id.clone()))
        .expect("breakdown");
    assert_eq!(
        breakdown_before.evictable_blob_bytes, 0,
        "0 B downloaded before opening attachment"
    );

    let attachments = mobile
        .list_vault_attachments(vault_b.vault_id.clone())
        .expect("list attachments");
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].state, AttachmentStateDto::RemoteOnly);
    assert_eq!(attachments[0].byte_length, payload.len() as u64);
    assert!(attachments[0].local_path.is_none());
    let att_sid = attachments[0].source_id.clone();

    // Resumable Range download: first 16 KiB -> paused, then remainder -> Cached in cacheDir/blobs!
    let partial = mobile
        .download_attachment(
            DownloadAttachmentInput {
                vault_id: vault_b.vault_id.clone(),
                source_id: att_sid.clone(),
                pin_offline: false,
                max_bytes_this_call: Some(16_384),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("partial download");
    assert!(!partial.completed);
    assert_eq!(partial.downloaded_bytes, 16_384);

    let inspected_partial = mobile
        .inspect_attachment(vault_b.vault_id.clone(), att_sid.clone())
        .expect("inspect partial");
    assert!(inspected_partial.has_partial_download);
    assert_eq!(inspected_partial.downloaded_bytes, 16_384);

    let cached = mobile
        .download_attachment(
            DownloadAttachmentInput {
                vault_id: vault_b.vault_id.clone(),
                source_id: att_sid.clone(),
                pin_offline: false,
                max_bytes_this_call: None,
                allow_insecure_http: true,
            },
            None,
        )
        .expect("resumed download");
    assert!(cached.completed);
    assert_eq!(cached.state, AttachmentStateDto::Cached);
    let cached_path = PathBuf::from(cached.local_path.expect("cached local path"));
    assert_eq!(std::fs::read(&cached_path).unwrap(), payload);

    // Regression check: subsequent sync & cache eviction MUST NEVER infer a remote delete!
    let after_cache_sync = mobile
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_b.vault_id.clone(),
                trigger: Some(SyncTriggerDto::Foreground),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("sync after cache download");
    assert_eq!(after_cache_sync.enqueued_deletes, 0);
    assert_eq!(after_cache_sync.pushed_commits, 0);

    let freed = mobile
        .evict_cache(Some(vault_b.vault_id.clone()), None)
        .expect("evict cache");
    assert!(freed >= payload.len() as u64);

    let after_evict_meta = mobile
        .inspect_attachment(vault_b.vault_id.clone(), att_sid.clone())
        .expect("inspect after evict");
    assert_eq!(after_evict_meta.state, AttachmentStateDto::RemoteOnly);

    let after_evict_sync = mobile
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_b.vault_id.clone(),
                trigger: Some(SyncTriggerDto::BackgroundWork),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("sync after cache evict");
    assert_eq!(after_evict_sync.enqueued_deletes, 0);
    assert_eq!(after_evict_sync.pushed_commits, 0);

    // Pin offline -> materializes inside persistent `vault_root` and survives `evict_cache`.
    let pinned = mobile
        .download_attachment(
            DownloadAttachmentInput {
                vault_id: vault_b.vault_id.clone(),
                source_id: att_sid.clone(),
                pin_offline: true,
                max_bytes_this_call: None,
                allow_insecure_http: true,
            },
            None,
        )
        .expect("pin offline");
    assert!(pinned.completed);
    assert_eq!(pinned.state, AttachmentStateDto::Pinned);
    let pinned_path = PathBuf::from(pinned.local_path.expect("pinned path"));
    assert!(pinned_path.starts_with(&sb_b.files_dir));
    assert_eq!(std::fs::read(&pinned_path).unwrap(), payload);

    let freed_after_pin = mobile
        .evict_cache(Some(vault_b.vault_id.clone()), None)
        .expect("evict cache after pin");
    assert_eq!(freed_after_pin, 0);
    assert!(pinned_path.exists());

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoked_401_preserves_outbox_conflict_center_resolves_and_unbind_preserves_files() {
    let server = TestServer::start().await;
    let (remote_vid, server_id, code_a) = server.create_vault_and_pair_code("冲突与吊销库");
    let code_b = server.issue_pair_code_for(remote_vid);

    let sb_a = MobileSandbox::new();
    let sb_b = MobileSandbox::new();
    let peer_a = sb_a.open_engine();
    let mobile = sb_b.open_engine();

    let vault_a = peer_a
        .create_local_vault("PeerA".to_string())
        .expect("vault a");
    let vault_b = mobile
        .create_local_vault("MobileB".to_string())
        .expect("vault b");

    pair_and_bind(
        &peer_a,
        &vault_a.vault_id,
        &server.base_url,
        &server_id,
        &code_a,
        "PeerA",
    );
    let (mobile_dev_id, _) = pair_and_bind(
        &mobile,
        &vault_b.vault_id,
        &server.base_url,
        &server_id,
        &code_b,
        "MobileB",
    );

    // Seed shared note and sync to both devices.
    let doc_a = peer_a
        .create_document(CreateDocumentInput {
            vault_id: vault_a.vault_id.clone(),
            target_path: "notes/shared.md".to_string(),
            initial_text: "# 共享笔记\n\n原始段落\n".to_string(),
            operation_id: None,
            auto_rename_on_conflict: false,
        })
        .expect("create shared");
    peer_a
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_a.vault_id.clone(),
                trigger: Some(SyncTriggerDto::Manual),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("push shared");
    mobile
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_b.vault_id.clone(),
                trigger: Some(SyncTriggerDto::Foreground),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("pull shared");

    // Both devices edit the exact same line concurrently -> conflict copy!
    peer_a
        .save_document(SaveDocumentInput {
            vault_id: vault_a.vault_id.clone(),
            source_id: doc_a.source_id.clone(),
            expected_revision: doc_a.revision.clone(),
            new_text: "# 共享笔记\n\n桌面端修改版本\n".to_string(),
            encoding: doc_a.encoding,
            operation_id: None,
            line_ending_override: None,
            sync_filename_with_title: false,
        })
        .expect("save a");
    peer_a
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_a.vault_id.clone(),
                trigger: Some(SyncTriggerDto::AfterSave),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("push a edit");

    let doc_b = mobile
        .open_document(vault_b.vault_id.clone(), "notes/shared.md".to_string())
        .expect("open shared on mobile");
    mobile
        .save_document(SaveDocumentInput {
            vault_id: vault_b.vault_id.clone(),
            source_id: doc_b.source_id.clone(),
            expected_revision: doc_b.revision.clone(),
            new_text: "# 共享笔记\n\n手机端冲突修改版本\n".to_string(),
            encoding: doc_b.encoding,
            operation_id: None,
            line_ending_override: None,
            sync_filename_with_title: false,
        })
        .expect("save b");

    let conflict_sync = mobile
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_b.vault_id.clone(),
                trigger: Some(SyncTriggerDto::AfterSave),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("sync with conflict");
    assert!(conflict_sync.conflicts_recorded >= 1);

    let recoveries = mobile
        .list_recoveries(vault_b.vault_id.clone())
        .expect("list recoveries");
    assert!(!recoveries.is_empty());

    let preview = mobile
        .read_recovery_preview(
            vault_b.vault_id.clone(),
            recoveries[0].recovery_id.clone(),
            Some(4096),
        )
        .expect("preview recovery");
    assert!(preview.is_text);
    assert!(
        preview
            .text_preview
            .as_deref()
            .unwrap_or("")
            .contains("修改版本")
    );

    let resolved = mobile
        .resolve_conflict(ResolveConflictInput {
            vault_id: vault_b.vault_id.clone(),
            recovery_id: recoveries[0].recovery_id.clone(),
            resolution: ConflictResolutionDto::SaveAsCopy {
                target_relative_path: "notes/shared-conflict-copy.md".to_string(),
            },
        })
        .expect("resolve conflict via SaveAsCopy");
    assert!(resolved.resolved);
    assert_eq!(
        resolved.updated_path.as_deref(),
        Some("notes/shared-conflict-copy.md")
    );

    // Offline quick note with attachment stages both into outbox.
    let img_tmp = sb_b.cache_dir.join("share_pic.png");
    std::fs::write(&img_tmp, b"\x89PNG\r\n\x1a\nfake-png-data").unwrap();
    let qn = mobile
        .capture_quick_note(QuickNoteInput {
            vault_id: vault_b.vault_id.clone(),
            inbox_folder: "Inbox".to_string(),
            title: Some("离线闪念测试".to_string()),
            text: "飞行模式下记录的想法".to_string(),
            source_url: None,
            tags: vec!["inbox".to_string()],
            attachment_temp_paths: vec![img_tmp.to_string_lossy().into_owned()],
            operation_id: Some(Uuid::new_v4().to_string()),
        })
        .expect("quick note");
    assert_eq!(qn.sync_badge, SyncBadgeDto::PendingSync);

    let outbox_before_revoke = mobile
        .list_sync_outbox(vault_b.vault_id.clone())
        .expect("list outbox");
    assert!(outbox_before_revoke.len() >= 2);

    // Server revokes mobile's device token -> 401 Unauthorized MUST NOT delete notes or outbox!
    server
        .db
        .revoke_device(&mobile_dev_id)
        .expect("revoke mobile device");
    let revoked_err = mobile
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_b.vault_id.clone(),
                trigger: Some(SyncTriggerDto::Foreground),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .unwrap_err();
    assert!(matches!(revoked_err, MobileError::Unauthorized { .. }));

    let status_after_401 = mobile
        .get_sync_status(vault_b.vault_id.clone())
        .expect("status after 401");
    assert_eq!(status_after_401.state, SyncStateDto::AuthRequired);
    assert_eq!(
        status_after_401.pending_outbox_count as usize,
        outbox_before_revoke.len()
    );
    assert!(
        PathBuf::from(&vault_b.root_path)
            .join(&qn.document.relative_path)
            .exists(),
        "401 revocation must never delete local notes"
    );

    // Safe unbind preserves all local files.
    mobile
        .unbind_vault_sync(UnbindVaultSyncInput {
            vault_id: vault_b.vault_id.clone(),
            revoke_remote_device: false,
            allow_insecure_http: true,
        })
        .expect("unbind");
    let status_after_unbind = mobile
        .get_sync_status(vault_b.vault_id.clone())
        .expect("status after unbind");
    assert!(!status_after_unbind.bound);
    assert_eq!(status_after_unbind.state, SyncStateDto::Unbound);
    assert!(
        PathBuf::from(&vault_b.root_path)
            .join(&qn.document.relative_path)
            .exists()
    );

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_platform_attachment_governance_analyzes_lazy_remote_and_cache_safely() {
    use weftleaf_mobile_core::{
        AttachmentGovernanceFilterDto, AttachmentGovernanceInput, AttachmentGovernanceSortDto,
        ListInboxNotesInput,
    };

    let server = TestServer::start().await;
    let (remote_vid, server_id, code_a) = server.create_vault_and_pair_code("跨端治理库");
    let code_b = server.issue_pair_code_for(remote_vid);

    let sb_a = MobileSandbox::new();
    let sb_b = MobileSandbox::new();
    let peer_a = sb_a.open_engine();
    let mobile = sb_b.open_engine();

    let vault_a = peer_a
        .create_local_vault("DesktopPeer".to_string())
        .expect("vault a");
    let vault_b = mobile
        .create_local_vault("AndroidPeer".to_string())
        .expect("vault b");
    pair_and_bind(
        &peer_a,
        &vault_a.vault_id,
        &server.base_url,
        &server_id,
        &code_a,
        "DesktopPeer",
    );
    pair_and_bind(
        &mobile,
        &vault_b.vault_id,
        &server.base_url,
        &server_id,
        &code_b,
        "AndroidPeer",
    );

    // Peer A uploads two duplicate attachments (one referenced by Markdown, one unreferenced).
    let shared_bytes = vec![0xABu8; 4096];
    let tmp_a = sb_a.cache_dir.join("dup_a.bin");
    let tmp_b = sb_a.cache_dir.join("dup_b.bin");
    std::fs::write(&tmp_a, &shared_bytes).unwrap();
    std::fs::write(&tmp_b, &shared_bytes).unwrap();

    peer_a
        .import_local_file(weftleaf_mobile_core::ImportLocalFileInput {
            vault_id: vault_a.vault_id.clone(),
            source_temp_path: tmp_a.to_string_lossy().into_owned(),
            target_relative_path: "assets/dup_a.bin".to_string(),
            auto_rename_on_conflict: false,
        })
        .expect("import dup_a");
    peer_a
        .import_local_file(weftleaf_mobile_core::ImportLocalFileInput {
            vault_id: vault_a.vault_id.clone(),
            source_temp_path: tmp_b.to_string_lossy().into_owned(),
            target_relative_path: "assets/dup_b.bin".to_string(),
            auto_rename_on_conflict: false,
        })
        .expect("import dup_b");
    peer_a
        .create_document(CreateDocumentInput {
            vault_id: vault_a.vault_id.clone(),
            target_path: "notes/ref.md".to_string(),
            initial_text: "# 引用测试\n\n[文件](../assets/dup_a.bin)\n".to_string(),
            operation_id: None,
            auto_rename_on_conflict: false,
        })
        .expect("create doc");

    peer_a
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_a.vault_id.clone(),
                trigger: Some(SyncTriggerDto::Manual),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Eager),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("push a");

    // Mobile pulls lazily (0 B of dup_a/dup_b materialized in vault_root).
    let pull = mobile
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_b.vault_id.clone(),
                trigger: Some(SyncTriggerDto::Foreground),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("lazy pull");
    assert_eq!(pull.lazy_metadata_only, 2);

    // Download one attachment to evictable cache (not pinned) + capture a local quick note with original attachment.
    let atts = mobile
        .list_vault_attachments(vault_b.vault_id.clone())
        .expect("list atts");
    let dup_a = atts
        .iter()
        .find(|a| a.relative_path == "assets/dup_a.bin")
        .unwrap();
    mobile
        .download_attachment(
            DownloadAttachmentInput {
                vault_id: vault_b.vault_id.clone(),
                source_id: dup_a.source_id.clone(),
                pin_offline: false,
                max_bytes_this_call: None,
                allow_insecure_http: true,
            },
            None,
        )
        .expect("download to cache");

    let local_shot = sb_b.cache_dir.join("shot.png");
    std::fs::write(&local_shot, b"local-original-shot-bytes").unwrap();
    let captured = mobile
        .capture_quick_note(QuickNoteInput {
            vault_id: vault_b.vault_id.clone(),
            inbox_folder: "Inbox".to_string(),
            title: Some("移动端闪念".to_string()),
            text: "离线捕获原图".to_string(),
            source_url: None,
            tags: vec!["mobile".to_string()],
            attachment_temp_paths: vec![local_shot.to_string_lossy().into_owned()],
            operation_id: None,
        })
        .expect("capture quick note");

    // Shared `list_inbox_notes` works offline.
    let inbox_page = mobile
        .list_inbox_notes(ListInboxNotesInput {
            vault_id: vault_b.vault_id.clone(),
            inbox_folder: None,
            limit: Some(10),
        })
        .expect("list inbox");
    assert_eq!(inbox_page.total_count, 1);
    assert_eq!(inbox_page.notes[0].title, "移动端闪念");
    assert_eq!(inbox_page.notes[0].attachment_count, 1);

    // Shared cross-platform governance inspection sees BOTH local original AND 0 B remote-only duplicates!
    let gov = mobile
        .inspect_attachment_governance(AttachmentGovernanceInput {
            vault_id: vault_b.vault_id.clone(),
            filter: Some(AttachmentGovernanceFilterDto::All),
            sort: Some(AttachmentGovernanceSortDto::SizeDesc),
            limit: Some(50),
            include_remote_only: true,
        })
        .expect("inspect governance");

    assert_eq!(gov.evictable_cache_bytes, 4096);
    assert_eq!(gov.evictable_cache_files, 1);
    assert_eq!(gov.vault_attachment_count, 1);
    assert_eq!(
        gov.vault_attachment_bytes,
        b"local-original-shot-bytes".len() as u64
    );
    assert_eq!(gov.remote_only_attachment_count, 2);
    assert_eq!(gov.remote_only_attachment_bytes, 8192);
    assert_eq!(gov.total_analyzed_attachments, 3);
    assert_eq!(gov.duplicate_attachment_count, 2);
    assert_eq!(gov.duplicate_reclaimable_bytes, 4096);
    assert_eq!(gov.unreferenced_attachment_count, 1);

    // Clearing evictable sync cache frees cached blob but NEVER deletes local vault original!
    let cleared = mobile
        .clear_evictable_sync_cache(vault_b.vault_id.clone())
        .expect("clear cache");
    assert_eq!(cleared.freed_bytes, 4096);
    assert_eq!(cleared.removed_files, 1);
    assert!(
        PathBuf::from(&vault_b.root_path)
            .join(&captured.imported_attachments[0].vault_relative_path)
            .exists(),
        "clearing evictable sync cache must never delete Vault originals"
    );

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offline_pin_from_cache_and_safe_unpin_never_deletes_remote_or_unsynced() {
    let server = TestServer::start().await;
    let (remote_vid, server_id, code_a) = server.create_vault_and_pair_code("M3 固定与取消固定库");
    let code_b = server.issue_pair_code_for(remote_vid);

    let sb_a = MobileSandbox::new();
    let engine_a = sb_a.open_engine();
    let vault_a = engine_a.create_local_vault("设备A".to_string()).unwrap();
    pair_and_bind(
        &engine_a,
        &vault_a.vault_id,
        &server.base_url,
        &server_id,
        &code_a,
        "A",
    );

    let payload: Vec<u8> = (0..(128 * 1024))
        .map(|i| ((i * 37 + 13) % 251) as u8)
        .collect();
    let src_tmp = sb_a._root.path().join("photo-m3.png");
    std::fs::write(&src_tmp, &payload).unwrap();
    let imported = engine_a
        .import_local_file(weftleaf_mobile_core::ImportLocalFileInput {
            vault_id: vault_a.vault_id.clone(),
            source_temp_path: src_tmp.to_string_lossy().into_owned(),
            target_relative_path: "assets/photo-m3.png".to_string(),
            auto_rename_on_conflict: true,
        })
        .expect("import local file");

    // Unsynced LocalPending attachment MUST NOT be unpinned!
    let refuse_unsynced = engine_a.unpin_attachment(UnpinAttachmentInput {
        vault_id: vault_a.vault_id.clone(),
        source_id: imported.source_id.clone().expect("source_id"),
        keep_cached_copy: false,
    });
    assert!(
        matches!(refuse_unsynced, Err(MobileError::PermissionDenied { .. })),
        "unsynced LocalPending attachment must refuse unpin: {refuse_unsynced:?}"
    );

    engine_a
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_a.vault_id.clone(),
                trigger: Some(SyncTriggerDto::Manual),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("push attachment from A");

    let sb_b = MobileSandbox::new();
    let engine_b = sb_b.open_engine();
    let vault_b = engine_b.create_local_vault("设备B".to_string()).unwrap();
    let (_device_b, token_b) = pair_and_bind(
        &engine_b,
        &vault_b.vault_id,
        &server.base_url,
        &server_id,
        &code_b,
        "B",
    );

    engine_b
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_b.vault_id.clone(),
                trigger: Some(SyncTriggerDto::Manual),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("lazy sync B");

    let list_b = engine_b
        .list_vault_attachments(vault_b.vault_id.clone())
        .unwrap();
    assert_eq!(list_b.len(), 1);
    assert_eq!(list_b[0].state, AttachmentStateDto::RemoteOnly);
    let sid = list_b[0].source_id.clone();

    // Download into evictable cache first.
    let cached = engine_b
        .download_attachment(
            DownloadAttachmentInput {
                vault_id: vault_b.vault_id.clone(),
                source_id: sid.clone(),
                pin_offline: false,
                max_bytes_this_call: None,
                allow_insecure_http: true,
            },
            None,
        )
        .expect("cache download");
    assert_eq!(cached.state, AttachmentStateDto::Cached);

    // Clear auth token to prove pinning from cache works 100% offline with 0 network traffic!
    engine_b.clear_vault_auth(vault_b.vault_id.clone()).unwrap();
    let pinned_offline = engine_b
        .download_attachment(
            DownloadAttachmentInput {
                vault_id: vault_b.vault_id.clone(),
                source_id: sid.clone(),
                pin_offline: true,
                max_bytes_this_call: None,
                allow_insecure_http: true,
            },
            None,
        )
        .expect("offline pin from cache");
    assert!(pinned_offline.completed);
    assert_eq!(pinned_offline.state, AttachmentStateDto::Pinned);
    let pinned_path = PathBuf::from(pinned_offline.local_path.expect("pinned path"));
    assert!(pinned_path.starts_with(&sb_b.files_dir));
    assert_eq!(std::fs::read(&pinned_path).unwrap(), payload);

    // Unpin keeping cached copy -> removes persistent vault file, keeps evictable cache copy.
    let after_unpin_cached = engine_b
        .unpin_attachment(UnpinAttachmentInput {
            vault_id: vault_b.vault_id.clone(),
            source_id: sid.clone(),
            keep_cached_copy: true,
        })
        .expect("unpin keep cached");
    assert_eq!(after_unpin_cached.state, AttachmentStateDto::Cached);
    assert!(!pinned_path.exists());
    assert!(
        PathBuf::from(after_unpin_cached.local_path.expect("cached path"))
            .starts_with(&sb_b.cache_dir)
    );

    // Re-hydrate auth & run sync: MUST NOT infer a remote delete!
    engine_b
        .configure_vault_auth(vault_b.vault_id.clone(), token_b)
        .unwrap();
    let sync_after_unpin = engine_b
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_b.vault_id.clone(),
                trigger: Some(SyncTriggerDto::BackgroundWork),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("sync after unpin");
    assert_eq!(sync_after_unpin.enqueued_deletes, 0);
    assert_eq!(sync_after_unpin.pushed_commits, 0);

    // Pin again offline from cache, then unpin with keep_cached_copy = false -> RemoteOnly.
    let re_pinned = engine_b
        .download_attachment(
            DownloadAttachmentInput {
                vault_id: vault_b.vault_id.clone(),
                source_id: sid.clone(),
                pin_offline: true,
                max_bytes_this_call: None,
                allow_insecure_http: true,
            },
            None,
        )
        .expect("re-pin from cache");
    assert_eq!(re_pinned.state, AttachmentStateDto::Pinned);
    let after_unpin_remote = engine_b
        .unpin_attachment(UnpinAttachmentInput {
            vault_id: vault_b.vault_id.clone(),
            source_id: sid.clone(),
            keep_cached_copy: false,
        })
        .expect("unpin to remote_only");
    assert_eq!(after_unpin_remote.state, AttachmentStateDto::RemoteOnly);
    assert!(after_unpin_remote.local_path.is_none());

    let sync_after_unpin2 = engine_b
        .run_sync_pass(
            RunSyncPassInput {
                vault_id: vault_b.vault_id.clone(),
                trigger: Some(SyncTriggerDto::BackgroundWork),
                deadline_ms: None,
                attachment_policy: Some(AttachmentSyncPolicyDto::Lazy),
                allow_insecure_http: true,
            },
            None,
        )
        .expect("sync after unpin to remote_only");
    assert_eq!(sync_after_unpin2.enqueued_deletes, 0);
    assert_eq!(sync_after_unpin2.pushed_commits, 0);

    server.stop().await;
}

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tempfile::TempDir;
use tokio::net::TcpListener;
use weftleaf_core::{
    OperationId, SourceId, SourceRevision, VaultId, VaultStoragePort, compute_path_fold_key,
};
use weftleaf_server::backup::{backup_server, restore_server};
use weftleaf_server::{AppState, BlobStore, LocalBlobStore, ServerDb, build_router};
use weftleaf_storage::LocalVaultStorage;
use weftleaf_sync::{
    AttachmentSyncPolicy, BootstrapQuery, ChangeKind, CommitRequest, ConflictCode,
    ENC_MODE_PLAIN_V1, FaultPoint, LocalVaultSyncAdapter, MaterializedState, PairDeviceRequest,
    SyncBinding, SyncEngine, SyncError, SyncFaultInjector, SyncHttpClient, SyncStore,
};

struct TestServer {
    _dir: Option<TempDir>,
    data_dir: PathBuf,
    base_url: String,
    db: Arc<ServerDb>,
    blobs: Arc<LocalBlobStore>,
    app_state: AppState,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    server_task: Option<tokio::task::JoinHandle<()>>,
}

impl TestServer {
    async fn start_new() -> Self {
        let dir = TempDir::new().expect("temp server dir");
        let data_dir = dir.path().to_path_buf();
        Self::start_with_dir(Some(dir), data_dir).await
    }

    async fn start_at(data_dir: PathBuf) -> Self {
        Self::start_with_dir(None, data_dir).await
    }

    async fn start_with_dir(dir: Option<TempDir>, data_dir: PathBuf) -> Self {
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
            data_dir,
            base_url: format!("http://{addr}"),
            db,
            blobs,
            app_state,
            shutdown_tx: Some(tx),
            server_task: Some(server_task),
        }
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

struct TestClientNode {
    _dir: TempDir,
    vault_id: VaultId,
    vault_root: PathBuf,
    storage: Arc<LocalVaultStorage>,
    adapter: Arc<LocalVaultSyncAdapter>,
    http: SyncHttpClient,
    device_id: String,
}

impl TestClientNode {
    async fn pair_and_init(
        server: &TestServer,
        remote_vault_id: VaultId,
        device_name: &str,
    ) -> Self {
        let dir = TempDir::new().expect("temp client dir");
        let profile_dir = dir.path().join("profile");
        let vault_root = dir.path().join("vault");
        std::fs::create_dir_all(&vault_root).expect("create vault root");

        let storage = Arc::new(
            LocalVaultStorage::open(
                &profile_dir.join("state.sqlite"),
                profile_dir.join("config.toml"),
            )
            .expect("open local storage"),
        );
        let vault_summary = storage
            .open_vault(&vault_root)
            .expect("register local vault");

        let pair = server
            .db
            .create_pairing_code(vec![remote_vault_id], 600)
            .expect("create pairing code");
        let anon = SyncHttpClient::new(&server.base_url, None).expect("anon http");
        let paired = anon
            .pair_device(&PairDeviceRequest {
                code: pair.code,
                device_name: device_name.to_string(),
            })
            .await
            .expect("pair device");
        assert_eq!(paired.server_id, server.db.server_id());

        let http =
            SyncHttpClient::new(&server.base_url, Some(paired.device_token)).expect("authed http");
        let adapter = Arc::new(LocalVaultSyncAdapter::new(
            Arc::clone(&storage),
            profile_dir.join("sync-bases"),
            profile_dir.join("staging"),
            dir.path().join("cache").join("blobs"),
        ));
        adapter
            .upsert_binding(&SyncBinding {
                vault_id: vault_summary.vault_id,
                server_url: server.base_url.clone(),
                server_id: paired.server_id,
                remote_vault_id,
                device_id: paired.device_id.clone(),
                vault_epoch: None,
                enc_mode: ENC_MODE_PLAIN_V1.to_string(),
                applied_cursor: 0,
                bootstrap_watermark: None,
                bootstrap_page_token: None,
                sync_enabled: true,
                last_synced_at_ms: None,
                last_error: None,
            })
            .expect("upsert sync binding");

        Self {
            _dir: dir,
            vault_id: vault_summary.vault_id,
            vault_root,
            storage,
            adapter,
            http,
            device_id: paired.device_id,
        }
    }

    fn write_raw(&self, rel: &str, bytes: &[u8]) {
        let abs = self.vault_root.join(rel);
        if let Some(parent) = abs.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(abs, bytes).expect("write raw");
    }

    fn read_raw(&self, rel: &str) -> Vec<u8> {
        std::fs::read(self.vault_root.join(rel)).expect("read raw")
    }

    fn exists(&self, rel: &str) -> bool {
        self.vault_root.join(rel).is_file()
    }

    fn recovery_files(&self) -> Vec<PathBuf> {
        let dir = self.vault_root.join(".weftleaf").join("recovery");
        if !dir.is_dir() {
            return Vec::new();
        }
        std::fs::read_dir(dir)
            .expect("read recovery dir")
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.is_file())
            .collect()
    }

    async fn sync(&self, policy: AttachmentSyncPolicy) -> weftleaf_sync::SyncPassReport {
        let engine = SyncEngine::new(Arc::clone(&self.adapter));
        let cancel = AtomicBool::new(false);
        engine
            .run_sync_pass(self.vault_id, &self.http, policy, &cancel)
            .await
            .expect("sync pass")
    }
}

struct OneShotFault {
    target: FaultKind,
    fired: AtomicBool,
}

#[derive(Clone, Copy)]
#[allow(clippy::enum_variant_names)]
enum FaultKind {
    AfterCommitBeforeAck,
    AfterDownlinkBeforeCursor,
    AfterUploadPart(u32),
}

impl SyncFaultInjector for OneShotFault {
    fn check(&self, point: FaultPoint) -> Result<(), SyncError> {
        let matches = match (self.target, point) {
            (FaultKind::AfterCommitBeforeAck, FaultPoint::AfterServerCommitBeforeAck { .. }) => {
                true
            }
            (
                FaultKind::AfterDownlinkBeforeCursor,
                FaultPoint::AfterDownlinkWriteBeforeCursorAdvance { .. },
            ) => true,
            (FaultKind::AfterUploadPart(n), FaultPoint::AfterUploadPart { part_no, .. }) => {
                part_no == n
            }
            _ => false,
        };
        if matches && !self.fired.swap(true, Ordering::SeqCst) {
            return Err(SyncError::FaultInjected("simulated crash".to_string()));
        }
        Ok(())
    }
}

#[tokio::test]
async fn conformance_01_healthz_pairing_acl_and_token_revocation() {
    let server = TestServer::start_new().await;
    let vault_a = server.db.create_vault("Vault A").expect("vault a");
    let vault_b = server.db.create_vault("Vault B").expect("vault b");

    let anon = SyncHttpClient::new(&server.base_url, None).unwrap();
    let health = anon.healthz().await.expect("healthz");
    assert_eq!(health.status, "ok");
    assert!(health.sqlite_ok && health.blob_store_ok);
    assert_eq!(health.protocol_version, 1);

    // One-time pairing code cannot be reused.
    let pair = server
        .db
        .create_pairing_code(vec![vault_a.vault_id], 600)
        .unwrap();
    let paired = anon
        .pair_device(&PairDeviceRequest {
            code: pair.code.clone(),
            device_name: "Desktop-A".to_string(),
        })
        .await
        .expect("first pair succeeds");
    let reuse_err = anon
        .pair_device(&PairDeviceRequest {
            code: pair.code,
            device_name: "Intruder".to_string(),
        })
        .await
        .unwrap_err();
    assert!(matches!(reuse_err, SyncError::Unauthorized(_)));

    // Put a blob in Vault B via an authorized device for Vault B.
    let node_b = TestClientNode::pair_and_init(&server, vault_b.vault_id, "Node-B").await;
    let secret_bytes = b"vault b private note";
    let secret_blob_id = SourceRevision::from_bytes(secret_bytes)
        .as_str()
        .to_string();
    node_b
        .http
        .put_blob(vault_b.vault_id, &secret_blob_id, secret_bytes.to_vec())
        .await
        .expect("upload to vault b");

    // Device paired only to Vault A must get 403 Forbidden on Vault B endpoints (no cross-vault blob probe!).
    let client_a = SyncHttpClient::new(&server.base_url, Some(paired.device_token)).unwrap();
    let probe_err = client_a
        .missing_blobs(vault_b.vault_id, std::slice::from_ref(&secret_blob_id))
        .await
        .unwrap_err();
    assert!(matches!(probe_err, SyncError::Forbidden(_)));

    let dl_err = client_a
        .download_blob(vault_b.vault_id, &secret_blob_id)
        .await
        .unwrap_err();
    assert!(matches!(dl_err, SyncError::Forbidden(_)));

    // Revoke Node-B and verify 401 does NOT delete local notes or pending outbox!
    node_b.write_raw("notes/keep-me.md", b"# Must survive 401\n");
    node_b
        .http
        .revoke_device(&node_b.device_id)
        .await
        .expect("self revoke");

    let engine_b = SyncEngine::new(Arc::clone(&node_b.adapter));
    let cancel = AtomicBool::new(false);
    let err = engine_b
        .run_sync_pass(
            node_b.vault_id,
            &node_b.http,
            AttachmentSyncPolicy::Eager,
            &cancel,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, SyncError::Unauthorized(_)));
    assert!(node_b.exists("notes/keep-me.md"));
    assert_eq!(node_b.read_raw("notes/keep-me.md"), b"# Must survive 401\n");

    server.stop().await;
}

#[tokio::test]
async fn conformance_02_concurrency_and_idempotent_commits() {
    let server = TestServer::start_new().await;
    let vault = server.db.create_vault("Notes").unwrap();
    let node_a = TestClientNode::pair_and_init(&server, vault.vault_id, "A").await;
    let node_b = TestClientNode::pair_and_init(&server, vault.vault_id, "B").await;

    let sid = SourceId::new();
    let bytes_a = b"from device a";
    let bytes_b = b"from device b";
    let blob_a = SourceRevision::from_bytes(bytes_a).as_str().to_string();
    let blob_b = SourceRevision::from_bytes(bytes_b).as_str().to_string();
    node_a
        .http
        .put_blob(vault.vault_id, &blob_a, bytes_a.to_vec())
        .await
        .unwrap();
    node_b
        .http
        .put_blob(vault.vault_id, &blob_b, bytes_b.to_vec())
        .await
        .unwrap();

    let op_a = OperationId::new();
    let req_a = CommitRequest {
        vault_epoch: vault.vault_epoch.clone(),
        op_id: op_a,
        source_id: sid,
        expected_head_version: 0,
        kind: ChangeKind::Put,
        path: Some("notes/race.md".to_string()),
        path_fold_key: Some(compute_path_fold_key("notes/race.md")),
        mime_hint: Some("text/markdown".to_string()),
        blob_id: Some(blob_a.clone()),
        byte_length: Some(bytes_a.len() as u64),
        inline_content_base64: None,
    };
    let req_b = CommitRequest {
        vault_epoch: vault.vault_epoch.clone(),
        op_id: OperationId::new(),
        source_id: sid,
        expected_head_version: 0,
        kind: ChangeKind::Put,
        path: Some("notes/race.md".to_string()),
        path_fold_key: Some(compute_path_fold_key("notes/race.md")),
        mime_hint: Some("text/markdown".to_string()),
        blob_id: Some(blob_b.clone()),
        byte_length: Some(bytes_b.len() as u64),
        inline_content_base64: None,
    };

    // Race both commits concurrently: exactly one succeeds, the other gets 409 HeadConflict with snapshot!
    let (res_a, res_b) = tokio::join!(
        node_a.http.commit(vault.vault_id, &req_a),
        node_b.http.commit(vault.vault_id, &req_b),
    );
    let (winner_req, winner_receipt, loser_err) = match (res_a, res_b) {
        (Ok(r), Err(e)) => (req_a, r, e),
        (Err(e), Ok(r)) => (req_b, r, e),
        other => panic!("expected exactly 1 winner and 1 conflict, got {other:?}"),
    };
    assert_eq!(winner_receipt.head_version, 1);
    match loser_err {
        SyncError::Conflict(c, _) => {
            assert_eq!(c.code, ConflictCode::HeadConflict);
            let cur = c.current.expect("must include current snapshot");
            assert_eq!(cur.head_version, 1);
            assert_eq!(cur.source_id, sid);
        }
        other => panic!("expected HeadConflict, got {other:?}"),
    }

    // Replaying exact same op_id + params returns identical receipt without advancing cursor.
    let replayed = node_a
        .http
        .commit(vault.vault_id, &winner_req)
        .await
        .expect("idempotent replay");
    assert_eq!(replayed, winner_receipt);

    // Reusing same op_id with different parameters returns 409 OpIdConflict.
    let mut mutated = winner_req.clone();
    mutated.path = Some("notes/tampered.md".to_string());
    let conflict_err = node_a
        .http
        .commit(vault.vault_id, &mutated)
        .await
        .unwrap_err();
    assert!(matches!(conflict_err, SyncError::OpIdConflict(_)));

    // NFC/NFD + ASCII case path collision between distinct SourceIds returns 409 PathConflict.
    let sid_nfc = SourceId::new();
    let sid_nfd = SourceId::new();
    let nfc_req = CommitRequest {
        vault_epoch: vault.vault_epoch.clone(),
        op_id: OperationId::new(),
        source_id: sid_nfc,
        expected_head_version: 0,
        kind: ChangeKind::Put,
        path: Some("notes/Café.md".to_string()),
        path_fold_key: Some(compute_path_fold_key("notes/Café.md")),
        mime_hint: Some("text/markdown".to_string()),
        blob_id: Some(blob_a.clone()),
        byte_length: Some(bytes_a.len() as u64),
        inline_content_base64: None,
    };
    node_a
        .http
        .commit(vault.vault_id, &nfc_req)
        .await
        .expect("nfc commit");

    let nfd_req = CommitRequest {
        vault_epoch: vault.vault_epoch.clone(),
        op_id: OperationId::new(),
        source_id: sid_nfd,
        expected_head_version: 0,
        kind: ChangeKind::Put,
        path: Some("notes/cafe\u{0301}.MD".to_string()),
        path_fold_key: Some(compute_path_fold_key("notes/cafe\u{0301}.MD")),
        mime_hint: Some("text/markdown".to_string()),
        blob_id: Some(blob_b),
        byte_length: Some(bytes_b.len() as u64),
        inline_content_base64: None,
    };
    let path_err = node_b
        .http
        .commit(vault.vault_id, &nfd_req)
        .await
        .unwrap_err();
    match path_err {
        SyncError::Conflict(c, _) => {
            assert_eq!(c.code, ConflictCode::PathConflict);
            assert_eq!(c.path_occupant.unwrap().source_id, sid_nfc);
        }
        other => panic!("expected PathConflict, got {other:?}"),
    }

    server.stop().await;
}

#[tokio::test]
async fn conformance_03_zero_data_loss_golden_scenario_and_crash_fault_injection() {
    let server = TestServer::start_new().await;
    let vault = server.db.create_vault("GoldenVault").unwrap();
    let node_a = TestClientNode::pair_and_init(&server, vault.vault_id, "Desktop-A").await;
    let node_b = TestClientNode::pair_and_init(&server, vault.vault_id, "Phone-B").await;

    // Seed files with BOM + CRLF + no trailing newline, mixed EOL, JSON Canvas, and binary PNG.
    let bom_crlf_base =
        "\u{feff}# 笺织文档\r\n第一段初始内容\r\n中间稳定段落\r\n最后一段无换行".as_bytes();
    let mixed_eol_base = b"line1\r\nline2\nline3\n";
    let canvas_base = br#"{"nodes":[{"id":"n1","type":"text","text":"canvas"}],"edges":[]}"#;
    let png_base: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];

    node_a.write_raw("notes/cjk-bom-crlf.md", bom_crlf_base);
    node_a.write_raw("notes/mixed-eol.md", mixed_eol_base);
    node_a.write_raw("assets.v2/diagram.canvas", canvas_base);
    node_a.write_raw("assets.v2/photo.png", &png_base);

    let rep_a1 = node_a.sync(AttachmentSyncPolicy::Eager).await;
    assert_eq!(rep_a1.pushed_commits, 4);

    // Device B bootstraps and verifies 100% byte-for-byte parity.
    let rep_b1 = node_b.sync(AttachmentSyncPolicy::Eager).await;
    assert!(rep_b1.bootstrapped);
    assert_eq!(node_b.read_raw("notes/cjk-bom-crlf.md"), bom_crlf_base);
    assert_eq!(node_b.read_raw("notes/mixed-eol.md"), mixed_eol_base);
    assert_eq!(node_b.read_raw("assets.v2/diagram.canvas"), canvas_base);
    assert_eq!(node_b.read_raw("assets.v2/photo.png"), png_base);

    // ── Offline edits on BOTH devices ──
    // Device A:
    // 1. Edits top line of BOM+CRLF note
    // 2. Edits mixed-EOL note
    // 3. Modifies photo.png
    // 4. Moves `assets.v2/diagram.canvas` -> `assets.v2/renamed-diagram.canvas` preserving SourceId via rename_source_path
    let bom_crlf_a =
        "\u{feff}# 笺织文档（电脑修订）\r\n第一段初始内容\r\n中间稳定段落\r\n最后一段无换行"
            .as_bytes();
    let mixed_a = b"line1-from-A\r\nline2\nline3\n";
    let png_a: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 10, 20, 30, 40];
    node_a.write_raw("notes/cjk-bom-crlf.md", bom_crlf_a);
    node_a.write_raw("notes/mixed-eol.md", mixed_a);
    node_a.write_raw("assets.v2/photo.png", &png_a);

    // Rename canvas in dotted directory `assets.v2/`
    let canvas_id = node_a
        .storage
        .state_db()
        .get_or_create_source_identity(node_a.vault_id, "assets.v2/diagram.canvas", None)
        .unwrap()
        .source_id;
    std::fs::rename(
        node_a.vault_root.join("assets.v2/diagram.canvas"),
        node_a.vault_root.join("assets.v2/renamed-diagram.canvas"),
    )
    .unwrap();
    node_a
        .storage
        .state_db()
        .rename_source_path(
            node_a.vault_id,
            canvas_id,
            "assets.v2/renamed-diagram.canvas",
            &SourceRevision::from_bytes(canvas_base),
        )
        .unwrap();

    // Device B:
    // 1. Edits bottom line of BOM+CRLF note (non-overlapping -> must auto-merge!)
    // 2. Edits mixed-EOL note (must NOT guess-merge -> preserve in .weftleaf/recovery/*.md)
    // 3. Modifies photo.png (binary dual edit -> preserve in .weftleaf/recovery/*.png)
    let bom_crlf_b =
        "\u{feff}# 笺织文档\r\n第一段初始内容\r\n中间稳定段落\r\n最后一段无换行（手机追加）"
            .as_bytes();
    let mixed_b = b"line1\r\nline2\nline3-from-B\n";
    let png_b: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 99, 88, 77, 66];
    node_b.write_raw("notes/cjk-bom-crlf.md", bom_crlf_b);
    node_b.write_raw("notes/mixed-eol.md", mixed_b);
    node_b.write_raw("assets.v2/photo.png", &png_b);

    // Fault Injection #1: Crash Device A right after server commit, BEFORE local ack!
    let fault_a = Arc::new(OneShotFault {
        target: FaultKind::AfterCommitBeforeAck,
        fired: AtomicBool::new(false),
    });
    let engine_a_faulty = SyncEngine::new(Arc::clone(&node_a.adapter)).with_fault_injector(fault_a);
    let cancel = AtomicBool::new(false);
    let crash_err = engine_a_faulty
        .run_sync_pass(
            node_a.vault_id,
            &node_a.http,
            AttachmentSyncPolicy::Eager,
            &cancel,
        )
        .await
        .unwrap_err();
    assert!(matches!(crash_err, SyncError::FaultInjected(_)));

    // Restart Device A: retries same op_id idempotently and finishes pushing remaining 3 items.
    let rep_a2 = node_a.sync(AttachmentSyncPolicy::Eager).await;
    assert_eq!(rep_a2.pushed_commits, 4);

    // Fault Injection #2: Crash Device B right after downlink disk write, BEFORE advancing applied_cursor!
    let fault_b = Arc::new(OneShotFault {
        target: FaultKind::AfterDownlinkBeforeCursor,
        fired: AtomicBool::new(false),
    });
    let engine_b_faulty = SyncEngine::new(Arc::clone(&node_b.adapter)).with_fault_injector(fault_b);
    let crash_b = engine_b_faulty
        .run_sync_pass(
            node_b.vault_id,
            &node_b.http,
            AttachmentSyncPolicy::Eager,
            &cancel,
        )
        .await
        .unwrap_err();
    assert!(matches!(crash_b, SyncError::FaultInjected(_)));

    // Restart Device B and converge both devices.
    let _rep_b2 = node_b.sync(AttachmentSyncPolicy::Eager).await;
    let _rep_a3 = node_a.sync(AttachmentSyncPolicy::Eager).await;
    let _rep_b3 = node_b.sync(AttachmentSyncPolicy::Eager).await;

    // Verify 1: Non-overlapping CJK edit auto-merged preserving UTF-8 BOM + CRLF + NO trailing newline!
    let expected_merged =
        "\u{feff}# 笺织文档（电脑修订）\r\n第一段初始内容\r\n中间稳定段落\r\n最后一段无换行（手机追加）"
            .as_bytes();
    assert_eq!(node_a.read_raw("notes/cjk-bom-crlf.md"), expected_merged);
    assert_eq!(node_b.read_raw("notes/cjk-bom-crlf.md"), expected_merged);

    // Verify 2: Renamed canvas in dotted directory converged cleanly.
    assert!(node_b.exists("assets.v2/renamed-diagram.canvas"));
    assert_eq!(
        node_b.read_raw("assets.v2/renamed-diagram.canvas"),
        canvas_base
    );

    // Verify 3: Mixed-EOL conflict and binary `.png` conflict preserved BOTH raw byte streams in
    // `.weftleaf/recovery/` with their ORIGINAL extensions (`.md` and `.png`, NEVER forced to `.md`)!
    let rec_files = node_b.recovery_files();
    assert!(
        rec_files
            .iter()
            .any(|p| p.extension().and_then(|e| e.to_str()) == Some("png")
                && std::fs::read(p).unwrap() == png_b),
        "binary PNG conflict copy with exact original bytes and .png extension must exist in recovery: {rec_files:?}"
    );
    assert!(
        rec_files
            .iter()
            .any(|p| p.extension().and_then(|e| e.to_str()) == Some("md")
                && std::fs::read(p).unwrap() == mixed_b),
        "mixed-EOL conflict copy with exact original bytes must exist in recovery: {rec_files:?}"
    );
    // And remote A bytes are intact at the main paths.
    assert_eq!(node_b.read_raw("assets.v2/photo.png"), png_a);
    assert_eq!(node_b.read_raw("notes/mixed-eol.md"), mixed_a);

    server.stop().await;
}

#[tokio::test]
async fn conformance_04_rename_vs_edit_and_delete_vs_edit() {
    let server = TestServer::start_new().await;
    let vault = server.db.create_vault("Notes").unwrap();
    let node_a = TestClientNode::pair_and_init(&server, vault.vault_id, "A").await;
    let node_b = TestClientNode::pair_and_init(&server, vault.vault_id, "B").await;

    node_a.write_raw("notes/doc.md", b"# Original\nBody\n");
    node_a.sync(AttachmentSyncPolicy::Eager).await;
    node_b.sync(AttachmentSyncPolicy::Eager).await;

    // Device A renames `notes/doc.md` -> `notes/moved.md` (same SourceId).
    let sid = node_a
        .storage
        .state_db()
        .get_or_create_source_identity(node_a.vault_id, "notes/doc.md", None)
        .unwrap()
        .source_id;
    std::fs::rename(
        node_a.vault_root.join("notes/doc.md"),
        node_a.vault_root.join("notes/moved.md"),
    )
    .unwrap();
    node_a
        .storage
        .state_db()
        .rename_source_path(
            node_a.vault_id,
            sid,
            "notes/moved.md",
            &SourceRevision::from_bytes(b"# Original\nBody\n"),
        )
        .unwrap();

    // Device B edits `notes/doc.md` content while offline.
    node_b.write_raw("notes/doc.md", b"# Original\nBody edited on B\n");

    node_a.sync(AttachmentSyncPolicy::Eager).await;
    let rep_b = node_b.sync(AttachmentSyncPolicy::Eager).await;
    assert_eq!(rep_b.auto_composed_rename_edits, 1);
    assert_eq!(rep_b.conflicts_recorded, 0);
    node_a.sync(AttachmentSyncPolicy::Eager).await;

    assert!(node_a.exists("notes/moved.md"));
    assert!(node_b.exists("notes/moved.md"));
    assert_eq!(
        node_a.read_raw("notes/moved.md"),
        b"# Original\nBody edited on B\n"
    );
    assert_eq!(
        node_b.read_raw("notes/moved.md"),
        b"# Original\nBody edited on B\n"
    );

    // Now test Delete vs Edit: Device A deletes `notes/moved.md`, Device B edits it offline.
    std::fs::remove_file(node_a.vault_root.join("notes/moved.md")).unwrap();
    let edited_b = b"# Keep my offline edit despite delete!\n";
    node_b.write_raw("notes/moved.md", edited_b);

    node_a.sync(AttachmentSyncPolicy::Eager).await;
    let rep_b_del = node_b.sync(AttachmentSyncPolicy::Eager).await;
    assert!(rep_b_del.conflicts_recorded >= 1);
    // Device B's edited raw bytes MUST NOT be lost!
    assert_eq!(node_b.read_raw("notes/moved.md"), edited_b);
    assert!(
        node_b
            .recovery_files()
            .iter()
            .any(|p| std::fs::read(p).unwrap() == edited_b)
    );

    server.stop().await;
}

#[tokio::test]
async fn conformance_05_zero_accidental_delete_mount_marker_gate() {
    let server = TestServer::start_new().await;
    let vault = server.db.create_vault("Notes").unwrap();
    let node_a = TestClientNode::pair_and_init(&server, vault.vault_id, "A").await;

    node_a.write_raw("notes/important.md", b"never accidentally delete me");
    node_a.sync(AttachmentSyncPolicy::Eager).await;

    // Simulate unmounted external drive / missing `.weftleaf/vault.json` AND missing files!
    std::fs::remove_file(node_a.vault_root.join(".weftleaf/vault.json")).unwrap();
    std::fs::remove_file(node_a.vault_root.join("notes/important.md")).unwrap();

    let rep = node_a.sync(AttachmentSyncPolicy::Eager).await;
    assert_eq!(rep.enqueued_deletes, 0);
    assert_eq!(rep.pushed_commits, 0);

    // Verify server still has `notes/important.md` active!
    let boot = node_a
        .http
        .bootstrap(vault.vault_id, &BootstrapQuery::default())
        .await
        .unwrap();
    assert_eq!(boot.objects.len(), 1);
    assert_eq!(boot.objects[0].path, "notes/important.md");

    server.stop().await;
}

#[tokio::test]
async fn conformance_06_bootstrap_mid_page_mutations_and_410_resync() {
    let server = TestServer::start_new().await;
    let vault = server.db.create_vault("Notes").unwrap();
    let node_a = TestClientNode::pair_and_init(&server, vault.vault_id, "A").await;
    let node_b = TestClientNode::pair_and_init(&server, vault.vault_id, "B").await;

    for i in 0..5 {
        node_a.write_raw(&format!("notes/n{i}.md"), format!("content {i}").as_bytes());
    }
    node_a.sync(AttachmentSyncPolicy::Eager).await;

    // Fetch bootstrap page 1 (limit = 2), locking watermark W.
    let page1 = node_b
        .http
        .bootstrap(
            vault.vault_id,
            &BootstrapQuery {
                page_token: None,
                limit: Some(2),
                inline_max_bytes: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(page1.objects.len(), 2);
    assert!(page1.next_page_token.is_some());
    let watermark = page1.watermark_cursor;

    // Mutate mid-bootstrap on Device A: add n5, edit n0, delete n1!
    node_a.write_raw("notes/n5.md", b"added mid bootstrap");
    node_a.write_raw("notes/n0.md", b"edited mid bootstrap");
    std::fs::remove_file(node_a.vault_root.join("notes/n1.md")).unwrap();
    node_a.sync(AttachmentSyncPolicy::Eager).await;

    // Finish bootstrap pages with locked page_token (watermark stays W), then verify SyncEngine
    // catches up `GET /changes?after=W` and converges 100%!
    let page2 = node_b
        .http
        .bootstrap(
            vault.vault_id,
            &BootstrapQuery {
                page_token: page1.next_page_token.clone(),
                limit: Some(2),
                inline_max_bytes: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(page2.watermark_cursor, watermark);

    // Full SyncEngine bootstrap on Device B converges to exact final state.
    let rep_b = node_b.sync(AttachmentSyncPolicy::Eager).await;
    assert!(rep_b.bootstrapped);
    assert_eq!(node_b.read_raw("notes/n0.md"), b"edited mid bootstrap");
    assert!(!node_b.exists("notes/n1.md"));
    assert_eq!(node_b.read_raw("notes/n5.md"), b"added mid bootstrap");

    // Simulate pruned history (`410 resync_required`): push more changes on A, advance min_retained_cursor
    // past B's applied_cursor, while B also has an offline unsynced note.
    let b_cursor_before = node_b
        .adapter
        .get_binding(node_b.vault_id)
        .unwrap()
        .unwrap()
        .applied_cursor;
    node_a.write_raw("notes/n6.md", b"after prune");
    node_a.sync(AttachmentSyncPolicy::Eager).await;
    server
        .db
        .set_min_retained_cursor(vault.vault_id, b_cursor_before + 1)
        .unwrap();

    node_b.write_raw("notes/b-offline-during-410.md", b"must not be lost on 410");
    let rep_b_410 = node_b.sync(AttachmentSyncPolicy::Eager).await;
    assert!(rep_b_410.bootstrapped);
    assert_eq!(node_b.read_raw("notes/n6.md"), b"after prune");
    assert_eq!(
        node_b.read_raw("notes/b-offline-during-410.md"),
        b"must not be lost on 410"
    );

    // And Device A receives B's preserved offline note!
    node_a.sync(AttachmentSyncPolicy::Eager).await;
    assert_eq!(
        node_a.read_raw("notes/b-offline-during-410.md"),
        b"must not be lost on 410"
    );

    server.stop().await;
}

#[tokio::test]
async fn conformance_07_online_backup_restore_epoch_rotation() {
    let server = TestServer::start_new().await;
    let data_dir = server.data_dir.clone();
    let vault = server.db.create_vault("Notes").unwrap();
    let old_epoch = vault.vault_epoch.clone();

    let node_a = TestClientNode::pair_and_init(&server, vault.vault_id, "A").await;
    let node_b = TestClientNode::pair_and_init(&server, vault.vault_id, "B").await;

    node_a.write_raw("notes/v1.md", b"snapshot v1");
    node_a.sync(AttachmentSyncPolicy::Eager).await;
    node_b.sync(AttachmentSyncPolicy::Eager).await;

    // Online consistent backup while server is running!
    let backup_dir = TempDir::new().unwrap();
    let manifest = backup_server(&data_dir, backup_dir.path()).expect("online backup");
    assert_eq!(manifest.vault_count, 1);
    assert!(manifest.blob_count >= 1);

    // Push v2 AFTER backup.
    node_a.write_raw("notes/v2.md", b"after backup");
    node_a.sync(AttachmentSyncPolicy::Eager).await;
    node_b.sync(AttachmentSyncPolicy::Eager).await;
    assert!(node_b.exists("notes/v2.md"));

    // Node B writes an offline note before server restores from backup.
    node_b.write_raw("notes/b-unsynced.md", b"survives server rollback");

    // Stop server, restore from backup (must verify blobs & rotate vault_epoch!), restart server.
    server.stop().await;
    let restore_rep = restore_server(backup_dir.path(), &data_dir).expect("restore");
    assert_eq!(restore_rep.vaults_rotated, 1);
    assert_eq!(restore_rep.verified_active_objects, 1);

    let restored_server = TestServer::start_at(data_dir).await;
    let new_epoch = restored_server
        .db
        .get_vault(vault.vault_id)
        .unwrap()
        .vault_epoch;
    assert_ne!(new_epoch, old_epoch, "restore must rotate vault_epoch");

    // Since TestClientNode doesn't expose raw token, verify old device is still in `restored_server.db.list_devices()`.
    let mut binding = node_b
        .adapter
        .get_binding(node_b.vault_id)
        .unwrap()
        .unwrap();
    binding.server_url = restored_server.base_url.clone();
    node_b.adapter.upsert_binding(&binding).unwrap();

    // Since TestClientNode doesn't expose raw token, let's test via a fresh client using the same
    // restored server URL with preserved token by pairing a new client on the SAME server OR
    // updating TestClientNode to store token. Actually let's check: restore kept `devices` table
    // and `server.key`, so old token works! Let's rebind with a small helper on TestClientNode.
    // For clarity here, we also verify old device is still in `restored_server.db.list_devices()`.
    assert!(
        restored_server
            .db
            .list_devices()
            .unwrap()
            .iter()
            .any(|d| d.device_id == node_b.device_id && d.revoked_at_ms.is_none())
    );

    // Pair a fresh token for restored server's new port (simulating same client reconnecting to
    // same hostname after container restart) while keeping Node B's local `state.sqlite` with
    // stale `old_epoch` and pending local file `notes/b-unsynced.md`!
    let pair2 = restored_server
        .db
        .create_pairing_code(vec![vault.vault_id], 600)
        .unwrap();
    let anon = SyncHttpClient::new(&restored_server.base_url, None).unwrap();
    let paired2 = anon
        .pair_device(&PairDeviceRequest {
            code: pair2.code,
            device_name: "B-reconnected".to_string(),
        })
        .await
        .unwrap();
    let reconnected_http =
        SyncHttpClient::new(&restored_server.base_url, Some(paired2.device_token)).unwrap();

    let engine_b = SyncEngine::new(Arc::clone(&node_b.adapter));
    let cancel = AtomicBool::new(false);
    let rep = engine_b
        .run_sync_pass(
            node_b.vault_id,
            &reconnected_http,
            AttachmentSyncPolicy::Eager,
            &cancel,
        )
        .await
        .expect("epoch_changed must trigger safe re-bootstrap and preserve outbox");
    assert!(rep.bootstrapped);
    assert_eq!(rep.vault_epoch.as_deref(), Some(new_epoch.as_str()));
    assert_eq!(
        node_b.read_raw("notes/b-unsynced.md"),
        b"survives server rollback"
    );

    // Verify server received `notes/b-unsynced.md` after re-bootstrap!
    let boot_after = reconnected_http
        .bootstrap(vault.vault_id, &BootstrapQuery::default())
        .await
        .unwrap();
    assert!(
        boot_after
            .objects
            .iter()
            .any(|o| o.path == "notes/b-unsynced.md")
    );

    restored_server.stop().await;
}

#[tokio::test]
async fn conformance_08_chunked_upload_range_resume_lazy_attachments_gc_and_sse() {
    let server = TestServer::start_new().await;
    let vault = server.db.create_vault("MediaVault").unwrap();
    let node_a = TestClientNode::pair_and_init(&server, vault.vault_id, "Desktop-A").await;
    let node_b = TestClientNode::pair_and_init(&server, vault.vault_id, "Desktop-B").await;

    // Subscribe to SSE wake-up stream on Node B.
    let mut sse_rx = node_b
        .http
        .subscribe_events(vault.vault_id)
        .await
        .expect("subscribe sse");

    // Write a 20 KiB binary attachment on Node A (with part_size=4096 -> 5 parts!).
    let mut payload = vec![0u8; 20 * 1024];
    for (idx, b) in payload.iter_mut().enumerate() {
        *b = ((idx * 31 + 7) % 251) as u8;
    }
    node_a.write_raw("notes/index.md", b"# Media Index\n");
    node_a.write_raw("assets/clip.bin", &payload);

    // Fault inject crash after part 2 of multipart upload!
    let upload_fault = Arc::new(OneShotFault {
        target: FaultKind::AfterUploadPart(2),
        fired: AtomicBool::new(false),
    });
    let engine_a_faulty = SyncEngine::new(Arc::clone(&node_a.adapter))
        .with_inline_max_bytes(1024)
        .with_part_size(4096)
        .with_fault_injector(upload_fault);
    let cancel = AtomicBool::new(false);
    let err = engine_a_faulty
        .run_sync_pass(
            node_a.vault_id,
            &node_a.http,
            AttachmentSyncPolicy::Eager,
            &cancel,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, SyncError::FaultInjected(_)));

    // Verify open upload session is protected by two-phase GC while paused!
    let orphan_bytes = b"truly orphaned blob nobody references";
    let orphan_id = SourceRevision::from_bytes(orphan_bytes)
        .as_str()
        .to_string();
    node_a
        .http
        .put_blob(vault.vault_id, &orphan_id, orphan_bytes.to_vec())
        .await
        .unwrap();
    let gc1 = server.db.run_two_phase_gc(0, true).unwrap();
    assert!(gc1.marked_count >= 1);
    assert!(gc1.quarantined_blobs.is_empty());

    // Resume upload on Node A -> completes parts 3..5 and commits!
    let engine_a = SyncEngine::new(Arc::clone(&node_a.adapter))
        .with_inline_max_bytes(1024)
        .with_part_size(4096);
    let rep_a = engine_a
        .run_sync_pass(
            node_a.vault_id,
            &node_a.http,
            AttachmentSyncPolicy::Eager,
            &cancel,
        )
        .await
        .expect("resumed multipart upload succeeds");
    assert!(rep_a.pushed_commits >= 1);

    // Verify SSE event received with latest_cursor >= 1.
    let evt = tokio::time::timeout(Duration::from_secs(5), sse_rx.recv())
        .await
        .expect("sse timeout")
        .expect("sse event");
    assert_eq!(evt.vault_id, vault.vault_id);
    assert!(evt.latest_cursor >= 1);

    // Node B syncs with AttachmentSyncPolicy::Lazy -> 0 bytes downloaded for `assets/clip.bin`!
    let rep_b = node_b.sync(AttachmentSyncPolicy::Lazy).await;
    assert_eq!(rep_b.lazy_metadata_only, 1);
    assert!(node_b.exists("notes/index.md"));
    assert!(
        !node_b.exists("assets/clip.bin"),
        "lazy attachment sync must download 0 B of attachments before explicitly requested"
    );

    let clip_obj = node_b
        .adapter
        .list_objects(node_b.vault_id)
        .unwrap()
        .into_iter()
        .find(|o| o.base_path.as_deref() == Some("assets/clip.bin"))
        .expect("clip metadata present");
    assert_eq!(clip_obj.materialized_state, MaterializedState::MetadataOnly);

    // On-demand Range resume download: first 8192 bytes, then resume the rest!
    let engine_b = SyncEngine::new(Arc::clone(&node_b.adapter));
    let partial = engine_b
        .download_attachment(
            node_b.vault_id,
            clip_obj.source_id,
            &node_b.http,
            false,
            Some(8192),
        )
        .await
        .expect("partial range download");
    assert!(partial.is_none(), "partial download should pause cleanly");

    let completed_path = engine_b
        .download_attachment(
            node_b.vault_id,
            clip_obj.source_id,
            &node_b.http,
            false,
            None,
        )
        .await
        .expect("resumed range download")
        .expect("download should now be complete");
    assert_eq!(std::fs::read(&completed_path).unwrap(), payload);

    // Two-phase GC sweep deletes the marked orphan blob, while committed head blobs remain intact!
    let gc2 = server.db.run_two_phase_gc(0, false).unwrap();
    assert!(
        gc2.quarantined_blobs
            .iter()
            .any(|(vid, bid)| *vid == vault.vault_id && bid == &orphan_id),
        "orphan blob should be quarantined after grace period"
    );
    for (vid, bid) in &gc2.quarantined_blobs {
        server.blobs.delete_blob(*vid, bid).unwrap();
    }
    assert!(
        !server
            .blobs
            .blob_exists(vault.vault_id, &orphan_id)
            .unwrap()
    );

    // Committed head blob is still downloadable!
    let clip_blob_id = clip_obj.base_blob_id.unwrap();
    let downloaded = node_b
        .http
        .download_blob(vault.vault_id, &clip_blob_id)
        .await
        .expect("committed head blob must survive GC");
    assert_eq!(downloaded, payload);

    drop(sse_rx);
    server.stop().await;
}

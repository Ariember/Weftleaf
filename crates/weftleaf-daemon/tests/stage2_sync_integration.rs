#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tokio::net::TcpListener;
use weftleaf_core::{
    AiClientPreset, CreateAiClientRequest, CreateDocumentRequest, DocumentWriteOptions, ErrorCode,
    LineEnding, LocalImageFormat, MemoryScope, OperationId, SaveDocumentOutcome,
    SaveDocumentRequest, SaveLocalImageRequest, SearchNotesRequest, SyncPairingRequest,
    SyncSetEnabledRequest, SyncStateKind, SyncUnbindRequest, TextEncodingInfo, VaultKind,
    encode_utf8_document,
};
use weftleaf_protocol::{
    CAPABILITY_SYNC, ClientKind, ProfilePaths, try_connect_existing,
    try_connect_existing_with_client,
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
        let state = AppState::new(Arc::clone(&db), blobs as Arc<dyn BlobStore>);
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

    async fn stop(mut self) {
        self.app_state.close_event_channels();
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.server_task.take() {
            let _ = handle.await;
        }
    }
}

struct DaemonProcessGuard(Option<Child>);

impl DaemonProcessGuard {
    fn spawn(profile: &ProfilePaths, idle_timeout_secs: u64) -> Self {
        let exe = PathBuf::from(env!("CARGO_BIN_EXE_weftleafd"));
        let child = Command::new(exe)
            .arg("--profile-dir")
            .arg(&profile.profile_dir)
            .arg("--idle-timeout-secs")
            .arg(idle_timeout_secs.to_string())
            .arg("--no-tray")
            .env_remove("WEFTLEAF_SYNC_DEBOUNCE_MS")
            .env_remove("WEFTLEAF_SYNC_POLL_MS")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn weftleafd test instance");
        Self(Some(child))
    }

    fn take_child(&mut self) -> Child {
        self.0.take().expect("child already taken")
    }
}

impl Drop for DaemonProcessGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

async fn wait_connect(
    profile: &ProfilePaths,
    kind: ClientKind,
) -> weftleaf_protocol::ConnectedClient {
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if let Ok(Some(c)) = try_connect_existing(profile, kind, "0.2.0-test").await {
            return c;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting to connect to test weftleafd");
}

fn minimal_png_bytes(marker: u8) -> Vec<u8> {
    // Valid 1x1 PNG header + custom comment byte to distinguish versions.
    let mut bytes = vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T', 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];
    bytes.push(marker);
    bytes
}

async fn wait_until_file_bytes(path: &Path, expected: &[u8], timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(actual) = std::fs::read(path)
            && actual == expected
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    let observed = std::fs::read(path).ok();
    panic!(
        "timed out waiting for `{}` to match expected {} bytes (observed: {:?})",
        path.display(),
        expected.len(),
        observed.map(|b| b.len())
    );
}

#[tokio::test]
async fn dual_daemon_realtime_sync_sse_search_and_security_boundaries() {
    verify_realtime_sync(1).await;
}

#[tokio::test]
#[ignore = "measures 20 settled saves across two real daemons"]
async fn measure_online_note_latency() {
    verify_realtime_sync(20).await;
}

async fn verify_realtime_sync(samples: usize) {
    let server = TestServer::start().await;
    let remote_vault = server
        .db
        .create_vault("DesktopNotes")
        .expect("create remote vault");
    let server_id = server.db.server_id().to_string();

    let tmp_a = TempDir::new().unwrap();
    let tmp_b = TempDir::new().unwrap();
    let profile_a = ProfilePaths::resolve(Some(&tmp_a.path().join("profile"))).unwrap();
    let profile_b = ProfilePaths::resolve(Some(&tmp_b.path().join("profile"))).unwrap();
    let vault_dir_a = tmp_a.path().join("vault-a");
    let vault_dir_b = tmp_b.path().join("vault-b");
    std::fs::create_dir_all(&vault_dir_a).unwrap();
    std::fs::create_dir_all(&vault_dir_b).unwrap();

    let _daemon_a = DaemonProcessGuard::spawn(&profile_a, 60);
    let _daemon_b = DaemonProcessGuard::spawn(&profile_b, 60);

    let mut conn_a = wait_connect(&profile_a, ClientKind::Desktop).await;
    let mut conn_b = wait_connect(&profile_b, ClientKind::Desktop).await;

    assert!(conn_a.handshake.has_capability(CAPABILITY_SYNC));
    assert!(conn_b.handshake.has_capability(CAPABILITY_SYNC));

    let va = conn_a
        .client
        .open_vault(vault_dir_a.to_string_lossy().into_owned())
        .await
        .expect("open vault A");
    let vb = conn_b
        .client
        .open_vault(vault_dir_b.to_string_lossy().into_owned())
        .await
        .expect("open vault B");

    // 1. Verify Memory vault pairing is strictly rejected in Stage 2 (CLOUD_SYNC_SPEC §7.2).
    let mem_dir = tmp_a.path().join("mem-global");
    std::fs::create_dir_all(&mem_dir).unwrap();
    let mem_vault = conn_a
        .client
        .open_vault_with_kind(
            mem_dir.to_string_lossy().into_owned(),
            VaultKind::Memory,
            Some(MemoryScope::Global),
        )
        .await
        .expect("open memory vault");
    let code_unused = server
        .db
        .create_pairing_code(vec![remote_vault.vault_id], 300)
        .expect("issue code")
        .code;
    let mem_pair_err = conn_a
        .client
        .pair_sync_vault(SyncPairingRequest {
            vault_id: mem_vault.vault_id,
            server_url: server.base_url.clone(),
            pairing_code: code_unused,
            device_name: Some("ShouldReject".to_string()),
            remote_vault_id: None,
        })
        .await
        .expect_err("memory vault pairing must be rejected");
    assert_eq!(mem_pair_err.code, ErrorCode::PermissionDenied);

    // 2. Verify external AiClient connection is hard-rejected from calling sync IPC ops.
    let created_ai = conn_a
        .client
        .create_ai_client(CreateAiClientRequest {
            preset: AiClientPreset::Codex,
            display_name: Some("Test Codex".to_string()),
            slug: Some("codex-sync-guard".to_string()),
        })
        .await
        .expect("create ai client");
    let mut ai_conn = try_connect_existing_with_client(
        &profile_a,
        ClientKind::McpBridge,
        "0.2.0-test",
        Some(created_ai.client.slug.as_str()),
        Some(created_ai.raw_token.as_str()),
    )
    .await
    .expect("connect ai client")
    .expect("daemon running");
    let ai_sync_err = ai_conn
        .client
        .get_sync_status(va.vault_id)
        .await
        .expect_err("AiClient must be denied sync IPC");
    assert_eq!(ai_sync_err.code, ErrorCode::PermissionDenied);
    drop(ai_conn);

    // 3. Pair Vault A via QR JSON payload (empty server_url) and Vault B via URL + code.
    let code_a = server
        .db
        .create_pairing_code(vec![remote_vault.vault_id], 300)
        .expect("issue code A")
        .code;
    let qr_json_a = serde_json::to_string(&PairingQrPayload {
        v: PAIRING_QR_VERSION,
        server_url: server.base_url.clone(),
        server_id,
        code: code_a,
    })
    .unwrap();
    let status_a = conn_a
        .client
        .pair_sync_vault(SyncPairingRequest {
            vault_id: va.vault_id,
            server_url: String::new(),
            pairing_code: qr_json_a,
            device_name: Some("Desktop-A".to_string()),
            remote_vault_id: None,
        })
        .await
        .expect("pair vault A");
    assert!(status_a.bound);
    assert_eq!(status_a.remote_vault_id, Some(remote_vault.vault_id));

    let code_b = server
        .db
        .create_pairing_code(vec![remote_vault.vault_id], 300)
        .expect("issue code B")
        .code;
    let status_b = conn_b
        .client
        .pair_sync_vault(SyncPairingRequest {
            vault_id: vb.vault_id,
            server_url: server.base_url.clone(),
            pairing_code: code_b,
            device_name: Some("Desktop-B".to_string()),
            remote_vault_id: None,
        })
        .await
        .expect("pair vault B");
    assert!(status_b.bound);

    // Wait briefly for SSE channels to establish on both daemons.
    let sse_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let sa = conn_a.client.get_sync_status(va.vault_id).await.unwrap();
        let sb = conn_b.client.get_sync_status(vb.vault_id).await.unwrap();
        if sa.sse_connected && sb.sse_connected {
            break;
        }
        assert!(
            Instant::now() < sse_deadline,
            "both peers must have an SSE subscription"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 4. Write a BOM + CRLF + no-trailing-newline CJK Markdown note + PNG image on Daemon A.
    let encoding = TextEncodingInfo {
        has_utf8_bom: true,
        line_ending: LineEnding::Crlf,
        trailing_newline: false,
    };
    let text = "# 笺织双端实时同步\n\n关键词：星轨同步验证\n![图](assets/pic.png)";
    let expected_md_bytes = encode_utf8_document(text, encoding, None).unwrap();

    let created_doc = conn_a
        .client
        .create_document(CreateDocumentRequest {
            vault_id: va.vault_id,
            relative_path: "notes/realtime.md".to_string(),
            content: String::new(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        })
        .await
        .expect("create note on A");
    let save_out = conn_a
        .client
        .save_document(SaveDocumentRequest {
            vault_id: va.vault_id,
            source_id: created_doc.source_id,
            expected_revision: created_doc.revision,
            content: text.to_string(),
            encoding,
            operation_id: OperationId::new(),
            options: DocumentWriteOptions {
                line_ending_override: None,
                sync_filename_with_title: false,
            },
        })
        .await
        .expect("save note on A");
    assert!(matches!(save_out, SaveDocumentOutcome::Saved { .. }));

    let png_bytes = minimal_png_bytes(0x42);
    let saved_img = conn_a
        .client
        .save_local_image(SaveLocalImageRequest {
            vault_id: va.vault_id,
            from_relative_path: "notes/realtime.md".to_string(),
            suggested_name: Some("pic.png".to_string()),
            format_hint: Some(LocalImageFormat::Png),
            bytes: png_bytes.clone(),
        })
        .await
        .expect("save png on A");

    // 5. WITHOUT manual trigger: debounced uplink on A + SSE wake-up on B must deliver exact bytes!
    let target_md_b = vault_dir_b.join("notes").join("realtime.md");
    let target_img_b = vault_dir_b.join(&saved_img.vault_relative_path);
    wait_until_file_bytes(&target_md_b, &expected_md_bytes, Duration::from_secs(10)).await;
    wait_until_file_bytes(&target_img_b, &png_bytes, Duration::from_secs(10)).await;

    // 6. Verify Daemon B automatically indexed the pulled remote note in FTS5!
    let search_deadline = Instant::now() + Duration::from_secs(8);
    let mut found_hit = false;
    while Instant::now() < search_deadline {
        let resp = conn_b
            .client
            .search_notes(SearchNotesRequest {
                vault_id: vb.vault_id,
                query: "星轨同步验证".to_string(),
                tag_filter: None,
                limit: Some(10),
                cursor: None,
            })
            .await
            .expect("search on B");
        if resp
            .hits
            .iter()
            .any(|h| h.relative_path == "notes/realtime.md")
        {
            found_hit = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(
        found_hit,
        "Daemon B FTS5 index should reflect pulled remote note"
    );

    let mut watch = wait_connect(&profile_b, ClientKind::Desktop).await;
    let mut timings = Vec::new();
    let mut expected_md_bytes = expected_md_bytes;
    let SaveDocumentOutcome::Saved {
        mut new_revision, ..
    } = save_out
    else {
        unreachable!()
    };
    for sample in 0..samples {
        tokio::time::sleep(Duration::from_millis(450)).await;
        let status = watch
            .client
            .send_request(weftleaf_protocol::ServiceRequest::WaitForSyncChange {
                vault_id: vb.vault_id,
                generation: None,
            })
            .await
            .unwrap();
        let weftleaf_protocol::ServiceResponse::SyncChangeGeneration(Some(current)) = status else {
            panic!("expected live sync watch");
        };
        let mut generation = Some(current);
        let content = format!("第 {sample} 次修改");
        expected_md_bytes = encode_utf8_document(&content, encoding, None).unwrap();
        let start = Instant::now();
        let outcome = conn_a
            .client
            .save_document(SaveDocumentRequest {
                vault_id: va.vault_id,
                source_id: created_doc.source_id,
                expected_revision: new_revision,
                content,
                encoding,
                operation_id: OperationId::new(),
                options: DocumentWriteOptions {
                    line_ending_override: None,
                    sync_filename_with_title: false,
                },
            })
            .await
            .unwrap();
        let SaveDocumentOutcome::Saved {
            new_revision: rev, ..
        } = outcome
        else {
            panic!("settled save conflicted")
        };
        new_revision = rev;
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let update = watch
                    .client
                    .send_request(weftleaf_protocol::ServiceRequest::WaitForSyncChange {
                        vault_id: vb.vault_id,
                        generation,
                    })
                    .await
                    .unwrap();
                let weftleaf_protocol::ServiceResponse::SyncChangeGeneration(Some(next)) = update
                else {
                    panic!("watch ended")
                };
                assert_ne!(Some(next), generation);
                generation = Some(next);
                let opened = conn_b
                    .client
                    .open_document(vb.vault_id, "notes/realtime.md".into())
                    .await
                    .unwrap();
                if opened.revision == new_revision {
                    break;
                }
            }
        })
        .await
        .expect("remote desktop should be notified and read the saved revision");
        timings.push(start.elapsed().as_millis());
    }
    if samples == 20 {
        timings.sort_unstable();
        println!(
            "save to notified peer read (ms), n=20: median={} p95={}",
            (timings[9] + timings[10]) / 2,
            timings[18]
        );
    }

    // No further event is published after this save. Reconnecting must fetch the missed change.
    server.app_state.close_event_channels();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let status = conn_b.client.get_sync_status(vb.vault_id).await.unwrap();
            if !status.sse_connected && status.state == SyncStateKind::Idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("peer should observe the disconnected stream");
    conn_a
        .client
        .create_document(CreateDocumentRequest {
            vault_id: va.vault_id,
            relative_path: "missed.md".into(),
            content: "断线期间的改动\n".into(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        })
        .await
        .unwrap();
    let missed = std::fs::read(vault_dir_a.join("missed.md")).unwrap();
    wait_until_file_bytes(
        &vault_dir_b.join("missed.md"),
        &missed,
        Duration::from_secs(8),
    )
    .await;

    // Unbinding with remote revocation preserves the last saved local bytes.
    conn_a
        .client
        .unbind_sync_vault(SyncUnbindRequest {
            vault_id: va.vault_id,
            revoke_remote_device: true,
        })
        .await
        .expect("unbind A");
    let after_unbind = conn_a.client.get_sync_status(va.vault_id).await.unwrap();
    assert!(!after_unbind.bound);
    assert_eq!(after_unbind.state, SyncStateKind::Unbound);
    assert_eq!(
        std::fs::read(vault_dir_a.join("notes").join("realtime.md")).unwrap(),
        expected_md_bytes
    );

    server.stop().await;
}

#[tokio::test]
async fn dual_daemon_conflict_recovery_preview_and_attachment_governance() {
    let server = TestServer::start().await;
    let remote_vault = server
        .db
        .create_vault("ConflictVault")
        .expect("create remote vault");

    let tmp_a = TempDir::new().unwrap();
    let tmp_b = TempDir::new().unwrap();
    let profile_a = ProfilePaths::resolve(Some(&tmp_a.path().join("profile"))).unwrap();
    let profile_b = ProfilePaths::resolve(Some(&tmp_b.path().join("profile"))).unwrap();
    let vault_dir_a = tmp_a.path().join("vault-a");
    let vault_dir_b = tmp_b.path().join("vault-b");
    std::fs::create_dir_all(&vault_dir_a).unwrap();
    std::fs::create_dir_all(&vault_dir_b).unwrap();

    let _daemon_a = DaemonProcessGuard::spawn(&profile_a, 60);
    let _daemon_b = DaemonProcessGuard::spawn(&profile_b, 60);
    let mut conn_a = wait_connect(&profile_a, ClientKind::Desktop).await;
    let mut conn_b = wait_connect(&profile_b, ClientKind::Desktop).await;

    let va = conn_a
        .client
        .open_vault(vault_dir_a.to_string_lossy().into_owned())
        .await
        .unwrap();
    let vb = conn_b
        .client
        .open_vault(vault_dir_b.to_string_lossy().into_owned())
        .await
        .unwrap();

    let code_a = server
        .db
        .create_pairing_code(vec![remote_vault.vault_id], 300)
        .unwrap()
        .code;
    let code_b = server
        .db
        .create_pairing_code(vec![remote_vault.vault_id], 300)
        .unwrap()
        .code;

    conn_a
        .client
        .pair_sync_vault(SyncPairingRequest {
            vault_id: va.vault_id,
            server_url: server.base_url.clone(),
            pairing_code: code_a,
            device_name: Some("A".to_string()),
            remote_vault_id: None,
        })
        .await
        .unwrap();
    conn_b
        .client
        .pair_sync_vault(SyncPairingRequest {
            vault_id: vb.vault_id,
            server_url: server.base_url.clone(),
            pairing_code: code_b,
            device_name: Some("B".to_string()),
            remote_vault_id: None,
        })
        .await
        .unwrap();

    // Seed shared note + referenced PNG + duplicate PNG + unreferenced PDF on A.
    let initial_md = "line1\nline2\nline3\nline4\nline5\n![p](assets/photo.png)\n";
    std::fs::write(vault_dir_a.join("shared.md"), initial_md).unwrap();
    std::fs::create_dir_all(vault_dir_a.join("assets")).unwrap();
    std::fs::create_dir_all(vault_dir_a.join("docs")).unwrap();
    let img_v1 = minimal_png_bytes(0x01);
    std::fs::write(vault_dir_a.join("assets/photo.png"), &img_v1).unwrap();
    std::fs::write(vault_dir_a.join("assets/photo-dup.png"), &img_v1).unwrap();
    std::fs::write(vault_dir_a.join("docs/manual.pdf"), b"%PDF-1.7\nhello").unwrap();

    conn_a.client.trigger_sync_now(va.vault_id).await.unwrap();
    conn_b.client.trigger_sync_now(vb.vault_id).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(vault_dir_b.join("shared.md")).unwrap(),
        initial_md
    );

    // Pause B, make overlapping conflict on `shared.md` AND binary conflict on `assets/photo.png`.
    conn_b
        .client
        .set_sync_enabled(SyncSetEnabledRequest {
            vault_id: vb.vault_id,
            enabled: false,
        })
        .await
        .unwrap();

    std::fs::write(
        vault_dir_a.join("shared.md"),
        "line1-from-A\nline2\nline3\nline4\nline5\n![p](assets/photo.png)\n",
    )
    .unwrap();
    std::fs::write(
        vault_dir_a.join("assets/photo.png"),
        minimal_png_bytes(0xAA),
    )
    .unwrap();
    conn_a.client.trigger_sync_now(va.vault_id).await.unwrap();

    std::fs::write(
        vault_dir_b.join("shared.md"),
        "line1-from-B\nline2\nline3\nline4\nline5\n![p](assets/photo.png)\n",
    )
    .unwrap();
    std::fs::write(
        vault_dir_b.join("assets/photo.png"),
        minimal_png_bytes(0xBB),
    )
    .unwrap();

    conn_b
        .client
        .set_sync_enabled(SyncSetEnabledRequest {
            vault_id: vb.vault_id,
            enabled: true,
        })
        .await
        .unwrap();
    // Resuming sync immediately schedules a background pass; calling `trigger_sync_now` serializes
    // behind it and guarantees reconciliation has settled before inspecting recoveries.
    let _rep_b = conn_b.client.trigger_sync_now(vb.vault_id).await.unwrap();

    // Verify Conflict Recovery Center listing + OpenRecoveryPreview for both .md and .png copies.
    let recoveries = conn_b.client.list_recoveries(vb.vault_id).await.unwrap();
    assert!(
        recoveries.len() >= 2,
        "expected both markdown and png conflict copies in recovery center, got {recoveries:?}"
    );
    let md_rec = recoveries
        .iter()
        .find(|r| r.relative_path == "shared.md")
        .expect("md recovery record");
    let png_rec = recoveries
        .iter()
        .find(|r| r.relative_path == "assets/photo.png")
        .expect("png recovery record");
    assert!(
        png_rec.recovery_path.ends_with(".png"),
        "binary conflict copy must preserve original .png extension: {}",
        png_rec.recovery_path
    );

    let md_preview = conn_b
        .client
        .open_recovery_preview(vb.vault_id, md_rec.recovery_id.clone())
        .await
        .expect("preview md conflict copy");
    assert!(md_preview.relative_path.starts_with(".weftleaf/recovery/"));
    let png_preview = conn_b
        .client
        .open_recovery_preview(vb.vault_id, png_rec.recovery_id.clone())
        .await
        .expect("preview png conflict copy");
    assert!(png_preview.relative_path.ends_with(".png"));

    let resolved = conn_b
        .client
        .resolve_recoveries(vb.vault_id, None)
        .await
        .unwrap();
    assert!(resolved >= 2);
    assert!(
        conn_b
            .client
            .list_recoveries(vb.vault_id)
            .await
            .unwrap()
            .is_empty()
    );

    // Verify Attachment & Local Cache Governance separation.
    let fake_cache_dir = profile_a.sync_cache_dir().join(va.vault_id.to_string());
    std::fs::create_dir_all(&fake_cache_dir).unwrap();
    std::fs::write(fake_cache_dir.join("cached.blob"), vec![7u8; 4096]).unwrap();

    // Restore duplicate PNGs on A so duplicate group count is deterministic.
    let dup_bytes = minimal_png_bytes(0x55);
    std::fs::write(vault_dir_a.join("assets/photo.png"), &dup_bytes).unwrap();
    std::fs::write(vault_dir_a.join("assets/photo-dup.png"), &dup_bytes).unwrap();

    let gov = conn_a
        .client
        .inspect_attachment_governance(va.vault_id)
        .await
        .expect("inspect governance");
    assert_eq!(gov.evictable_cache_bytes, 4096);
    assert_eq!(gov.evictable_cache_files, 1);
    assert_eq!(gov.vault_attachment_count, 3);
    assert_eq!(gov.duplicate_attachment_count, 2);
    assert_eq!(gov.duplicate_reclaimable_bytes, dup_bytes.len() as u64);
    assert!(gov.unreferenced_attachment_count >= 1);
    let photo_entry = gov
        .entries
        .iter()
        .find(|e| e.relative_path == "assets/photo.png")
        .unwrap();
    assert!(photo_entry.referenced_by_count >= 1);
    assert_eq!(photo_entry.duplicate_group_size, 2);

    // Clearing local cache frees 4096 B without touching ANY Vault original.
    let cleared = conn_a
        .client
        .clear_sync_cache(va.vault_id)
        .await
        .expect("clear cache");
    assert_eq!(cleared.freed_bytes, 4096);
    assert_eq!(cleared.removed_files, 1);
    assert!(vault_dir_a.join("assets/photo.png").exists());
    assert!(vault_dir_a.join("assets/photo-dup.png").exists());
    assert!(vault_dir_a.join("docs/manual.pdf").exists());

    server.stop().await;
}

#[tokio::test]
async fn non_tray_idle_shutdown_exits_cleanly_even_with_active_sse() {
    let server = TestServer::start().await;
    let remote_vault = server
        .db
        .create_vault("IdleExitVault")
        .expect("create remote vault");

    let tmp = TempDir::new().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    let vault_dir = tmp.path().join("vault");
    std::fs::create_dir_all(&vault_dir).unwrap();

    let mut daemon_guard = DaemonProcessGuard::spawn(&profile, 2);
    let mut conn = wait_connect(&profile, ClientKind::Desktop).await;
    let vault = conn
        .client
        .open_vault(vault_dir.to_string_lossy().into_owned())
        .await
        .unwrap();
    let code = server
        .db
        .create_pairing_code(vec![remote_vault.vault_id], 300)
        .unwrap()
        .code;
    conn.client
        .pair_sync_vault(SyncPairingRequest {
            vault_id: vault.vault_id,
            server_url: server.base_url.clone(),
            pairing_code: code,
            device_name: Some("IdleTest".to_string()),
            remote_vault_id: None,
        })
        .await
        .unwrap();

    // Wait for SSE to connect, then drop the IPC client completely.
    let sse_deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < sse_deadline {
        if conn
            .client
            .get_sync_status(vault.vault_id)
            .await
            .unwrap()
            .sse_connected
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(conn);

    // Non-tray daemon must exit cleanly once idle timeout (2s) elapses despite live SSE listener!
    let mut child = daemon_guard.take_child();
    let exit_deadline = Instant::now() + Duration::from_secs(8);
    let mut exit_status = None;
    while Instant::now() < exit_deadline {
        if let Ok(Some(status)) = child.try_wait() {
            exit_status = Some(status);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if let Some(status) = exit_status {
        let _ = child.wait();
        assert!(
            status.success(),
            "expected clean idle exit, got status {status}"
        );
    } else {
        let _ = child.kill();
        let _ = child.wait();
        panic!("non-tray weftleafd failed to idle-exit while SSE channel was open");
    }

    server.stop().await;
}

#[tokio::test]
async fn desktop_offline_quick_capture_syncs_lossless_attachments_and_filtered_governance() {
    use weftleaf_core::{
        AttachmentGovernanceFilter, AttachmentGovernanceSort, CaptureQuickNoteRequest,
        ListInboxNotesRequest, QuickNoteInlineImage,
    };

    let server = TestServer::start().await;
    let remote_vault = server
        .db
        .create_vault("离线闪念同步库")
        .expect("remote vault");
    let code_a = server
        .db
        .create_pairing_code(vec![remote_vault.vault_id], 300)
        .unwrap()
        .code;
    let code_b = server
        .db
        .create_pairing_code(vec![remote_vault.vault_id], 300)
        .unwrap()
        .code;

    let tmp_a = tempfile::tempdir().unwrap();
    let tmp_b = tempfile::tempdir().unwrap();
    let profile_a = ProfilePaths::resolve(Some(&tmp_a.path().join("profile"))).unwrap();
    let profile_b = ProfilePaths::resolve(Some(&tmp_b.path().join("profile"))).unwrap();
    let vault_dir_a = tmp_a.path().join("vault-a");
    let vault_dir_b = tmp_b.path().join("vault-b");
    std::fs::create_dir_all(&vault_dir_a).unwrap();
    std::fs::create_dir_all(&vault_dir_b).unwrap();

    let _daemon_a = DaemonProcessGuard::spawn(&profile_a, 60);
    let _daemon_b = DaemonProcessGuard::spawn(&profile_b, 60);
    let mut conn_a = wait_connect(&profile_a, ClientKind::Desktop).await;
    let mut conn_b = wait_connect(&profile_b, ClientKind::Desktop).await;

    let va = conn_a
        .client
        .open_vault(vault_dir_a.to_string_lossy().into_owned())
        .await
        .expect("open vault A");
    let vb = conn_b
        .client
        .open_vault(vault_dir_b.to_string_lossy().into_owned())
        .await
        .expect("open vault B");

    // 1. Capture offline BEFORE pairing with cloud sync!
    let external_pdf = tmp_a.path().join("spec-excerpt.bin");
    let external_bytes = b"lossless-offline-attachment-bytes-0123456789";
    std::fs::write(&external_pdf, external_bytes).unwrap();
    let pasted_png = minimal_png_bytes(0x7F);
    let op_id = OperationId::new();

    let req = CaptureQuickNoteRequest {
        vault_id: va.vault_id,
        inbox_folder: "Inbox".to_string(),
        title: Some("断网闪念记录".to_string()),
        text: "先离线写下想法，联网后自动同步。".to_string(),
        source_url: Some("https://weftleaf.local/offline".to_string()),
        tags: vec!["闪念".to_string(), "离线".to_string()],
        attachment_paths: vec![external_pdf.to_string_lossy().into_owned()],
        inline_images: vec![QuickNoteInlineImage {
            bytes: pasted_png.clone(),
            format: LocalImageFormat::Png,
            suggested_name: Some("clip.png".to_string()),
        }],
        operation_id: op_id,
    };

    let captured = conn_a
        .client
        .capture_quick_note(req.clone())
        .await
        .expect("offline capture quick note");
    assert!(!captured.replayed);
    assert_eq!(captured.imported_attachments.len(), 2);
    assert!(captured.document.relative_path.starts_with("Inbox/"));

    // Idempotent replay with identical OperationId never duplicates note or attachments.
    let replayed = conn_a
        .client
        .capture_quick_note(req)
        .await
        .expect("idempotent replay");
    assert!(replayed.replayed);
    assert_eq!(replayed.document.source_id, captured.document.source_id);

    // Offline inbox listing works immediately via daemon IPC.
    let listed = conn_a
        .client
        .list_inbox_notes(ListInboxNotesRequest {
            vault_id: va.vault_id,
            inbox_folder: Some("Inbox".to_string()),
            limit: Some(20),
        })
        .await
        .expect("list inbox notes");
    assert_eq!(listed.total_count, 1);
    assert_eq!(listed.notes[0].title, "断网闪念记录");
    assert_eq!(listed.notes[0].attachment_count, 2);

    // 2. Add a duplicate copy of `spec-excerpt.bin` and a `.canvas` file referencing it,
    // then verify cross-platform filtered attachment governance over IPC!
    std::fs::write(
        vault_dir_a.join("Inbox/assets/dup-copy.bin"),
        external_bytes,
    )
    .unwrap();
    std::fs::write(
        vault_dir_a.join("board.canvas"),
        r#"{"nodes":[{"id":"n1","type":"file","file":"Inbox/assets/dup-copy.bin","x":0,"y":0,"width":200,"height":120}],"edges":[]}"#,
    )
    .unwrap();

    let gov_all = conn_a
        .client
        .inspect_attachment_governance_filtered(
            va.vault_id,
            AttachmentGovernanceFilter::All,
            AttachmentGovernanceSort::SizeDesc,
            Some(50),
        )
        .await
        .expect("inspect governance all");
    assert_eq!(gov_all.vault_attachment_count, 3);
    assert_eq!(gov_all.duplicate_attachment_count, 2);
    assert_eq!(
        gov_all.duplicate_reclaimable_bytes,
        external_bytes.len() as u64
    );
    // All 3 attachments are referenced (2 by quick note MD, 1 by `board.canvas`)!
    assert_eq!(gov_all.unreferenced_attachment_count, 0);

    let gov_dups = conn_a
        .client
        .inspect_attachment_governance_filtered(
            va.vault_id,
            AttachmentGovernanceFilter::Duplicates,
            AttachmentGovernanceSort::PathAsc,
            Some(50),
        )
        .await
        .expect("inspect governance duplicates");
    assert_eq!(gov_dups.entries.len(), 2);
    assert!(gov_dups.entries.iter().all(|e| e.duplicate_group_size == 2));

    // 3. Pair BOTH daemons AFTER offline capture -> note & lossless PNG automatically sync to B!
    conn_a
        .client
        .pair_sync_vault(SyncPairingRequest {
            vault_id: va.vault_id,
            server_url: server.base_url.clone(),
            pairing_code: code_a,
            device_name: Some("DesktopInboxA".to_string()),
            remote_vault_id: None,
        })
        .await
        .expect("pair A");
    conn_b
        .client
        .pair_sync_vault(SyncPairingRequest {
            vault_id: vb.vault_id,
            server_url: server.base_url.clone(),
            pairing_code: code_b,
            device_name: Some("DesktopInboxB".to_string()),
            remote_vault_id: None,
        })
        .await
        .expect("pair B");

    conn_a
        .client
        .trigger_sync_now(va.vault_id)
        .await
        .expect("sync A");
    conn_b
        .client
        .trigger_sync_now(vb.vault_id)
        .await
        .expect("sync B");

    let synced_note_b = vault_dir_b.join(&captured.document.relative_path);
    let synced_png_b = vault_dir_b.join(&captured.imported_attachments[1].vault_relative_path);
    assert_eq!(
        std::fs::read(&synced_note_b).expect("synced inbox note on B"),
        std::fs::read(vault_dir_a.join(&captured.document.relative_path)).unwrap()
    );
    assert_eq!(
        std::fs::read(&synced_png_b).expect("synced lossless png on B"),
        pasted_png
    );

    server.stop().await;
}

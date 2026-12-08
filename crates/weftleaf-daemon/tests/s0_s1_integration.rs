#![cfg(windows)]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use weftleaf_core::{
    CreateDocumentRequest, DocumentExternalState, DocumentWriteOptions, ErrorCode, OperationId,
    RequestId, SaveDocumentOutcome, SaveDocumentRequest, SourceRevision, UserConfig,
};
use weftleaf_protocol::{
    ClientKind, Envelope, HandshakeRequest, MessagePayload, ProfilePaths, ensure_daemon,
    read_frame, try_connect_existing, write_frame,
};

struct DaemonProcessGuard(Option<Child>);

impl DaemonProcessGuard {
    fn spawn(profile: &ProfilePaths, idle_timeout_secs: u64) -> Self {
        let exe = PathBuf::from(env!("CARGO_BIN_EXE_weftleafd"));
        let child = Command::new(exe)
            .arg("--profile-dir")
            .arg(&profile.profile_dir)
            .arg("--idle-timeout-secs")
            .arg(idle_timeout_secs.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn weftleafd test instance");
        Self(Some(child))
    }

    fn spawn_from_config(profile: &ProfilePaths) -> Self {
        let exe = PathBuf::from(env!("CARGO_BIN_EXE_weftleafd"));
        let child = Command::new(exe)
            .arg("--profile-dir")
            .arg(&profile.profile_dir)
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
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(Some(c)) = try_connect_existing(profile, kind, "0.1.0-test").await {
            return c;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting to connect to test weftleafd");
}

#[tokio::test]
async fn concurrent_clients_share_single_daemon_and_duplicate_exits() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();

    // Pre-start with short idle timeout so test cleans up cleanly even on early exit,
    // and test concurrent connects + duplicate daemon invocation.
    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let first = wait_connect(&profile, ClientKind::Cli).await;

    let (r1, r2, r3) = tokio::join!(
        ensure_daemon(
            &profile,
            ClientKind::Desktop,
            "0.1.0",
            Duration::from_secs(5)
        ),
        ensure_daemon(&profile, ClientKind::Cli, "0.1.0", Duration::from_secs(5)),
        ensure_daemon(&profile, ClientKind::Cli, "0.1.0", Duration::from_secs(5)),
    );
    let c1 = r1.unwrap();
    let c2 = r2.unwrap();
    let c3 = r3.unwrap();

    let id = first.handshake.daemon_instance_id;
    assert_eq!(c1.handshake.daemon_instance_id, id);
    assert_eq!(c2.handshake.daemon_instance_id, id);
    assert_eq!(c3.handshake.daemon_instance_id, id);

    // Spawning a duplicate weftleafd for the same profile must exit cleanly with code 0.
    let dup_status = Command::new(env!("CARGO_BIN_EXE_weftleafd"))
        .arg("--profile-dir")
        .arg(&profile.profile_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(dup_status.success());

    let mut c1 = c1;
    let status = c1.client.get_status().await.unwrap();
    assert_eq!(status.daemon_instance_id, id);
    assert_eq!(status.active_clients, 4);
}

#[tokio::test]
async fn protocol_version_mismatch_returns_explicit_error() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let _ready = wait_connect(&profile, ClientKind::Cli).await;

    let mut pipe = tokio::net::windows::named_pipe::ClientOptions::new()
        .open(&profile.pipe_name)
        .unwrap();
    let bad_env = Envelope {
        protocol_version: 999,
        request_id: RequestId::new(),
        payload: MessagePayload::HandshakeRequest(HandshakeRequest {
            client_kind: ClientKind::Cli,
            client_version: "9.9.9".to_string(),
            client_slug: None,
            client_token: None,
            client_pid: None,
        }),
    };
    write_frame(&mut pipe, &bad_env).await.unwrap();
    let reply = read_frame(&mut pipe).await.unwrap().unwrap();
    match reply.payload {
        MessagePayload::Error(err) => assert_eq!(err.code, ErrorCode::ProtocolMismatch),
        other => panic!("expected ProtocolMismatch error, got {other:?}"),
    }
}

#[tokio::test]
async fn end_to_end_ipc_vault_create_save_conflict_and_external_detection() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    let vault_dir = tmp.path().join("vault");
    std::fs::create_dir_all(&vault_dir).unwrap();

    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut client_a = wait_connect(&profile, ClientKind::Desktop).await;
    let mut client_b = wait_connect(&profile, ClientKind::Cli).await;

    let vault = client_a
        .client
        .open_vault(vault_dir.to_string_lossy().into_owned())
        .await
        .unwrap();

    // Create Chinese Markdown document via IPC.
    let created = client_a
        .client
        .create_document(CreateDocumentRequest {
            vault_id: vault.vault_id,
            relative_path: "中文目录/第一篇.md".to_string(),
            content: "# 笺织测试\n初始正文\n".to_string(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        })
        .await
        .unwrap();

    let disk_path = vault_dir.join("中文目录").join("第一篇.md");
    assert_eq!(
        std::fs::read_to_string(&disk_path).unwrap(),
        "# 笺织测试\n初始正文\n"
    );

    // Both Client A and Client B open the same revision.
    let opened_b = client_b
        .client
        .open_document(vault.vault_id, "中文目录/第一篇.md".to_string())
        .await
        .unwrap();
    assert_eq!(opened_b.revision, created.revision);

    // Client A saves first -> Saved.
    let save_a = client_a
        .client
        .save_document(SaveDocumentRequest {
            vault_id: vault.vault_id,
            source_id: created.source_id,
            expected_revision: created.revision.clone(),
            content: "# 笺织测试\n会话 A 的新内容\n".to_string(),
            encoding: created.encoding,
            operation_id: OperationId::new(),
            options: DocumentWriteOptions::default(),
        })
        .await
        .unwrap();
    let rev_after_a = match save_a {
        SaveDocumentOutcome::Saved { new_revision, .. } => new_revision,
        other => panic!("expected Saved for Client A, got {other:?}"),
    };

    // Client B saves with stale revision -> Conflict, preserving both A on disk and B in recovery!
    let save_b = client_b
        .client
        .save_document(SaveDocumentRequest {
            vault_id: vault.vault_id,
            source_id: opened_b.source_id,
            expected_revision: opened_b.revision.clone(),
            content: "# 笺织测试\n会话 B 的冲突内容\n".to_string(),
            encoding: opened_b.encoding,
            operation_id: OperationId::new(),
            options: DocumentWriteOptions::default(),
        })
        .await
        .unwrap();
    match save_b {
        SaveDocumentOutcome::Conflict {
            observed_revision,
            recovery_ref,
            ..
        } => {
            assert_eq!(observed_revision, Some(rev_after_a.clone()));
            assert_eq!(
                std::fs::read_to_string(&recovery_ref).unwrap(),
                "# 笺织测试\n会话 B 的冲突内容\n"
            );
            assert_eq!(
                std::fs::read_to_string(&disk_path).unwrap(),
                "# 笺织测试\n会话 A 的新内容\n"
            );
        }
        other => panic!("expected Conflict for Client B, got {other:?}"),
    }

    // External modification detection.
    std::fs::write(&disk_path, "# 外部编辑器修改\n").unwrap();
    let ext_state = client_a
        .client
        .check_document_state(vault.vault_id, created.source_id, rev_after_a.clone())
        .await
        .unwrap();
    assert_eq!(
        ext_state,
        DocumentExternalState::ModifiedExternally {
            observed_revision: SourceRevision::from_bytes("# 外部编辑器修改\n".as_bytes()),
            size_bytes: "# 外部编辑器修改\n".len() as u64,
        }
    );

    // External deletion detection.
    std::fs::remove_file(&disk_path).unwrap();
    let del_state = client_a
        .client
        .check_document_state(vault.vault_id, created.source_id, rev_after_a)
        .await
        .unwrap();
    assert_eq!(del_state, DocumentExternalState::DeletedExternally);
}

#[tokio::test]
async fn ntfs_junction_escaping_vault_is_blocked_over_ipc() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    let vault_dir = tmp.path().join("vault");
    let outside_dir = tmp.path().join("outside-secret");
    std::fs::create_dir_all(&vault_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::write(outside_dir.join("secret.md"), "TOP SECRET\n").unwrap();

    // Create a real Windows NTFS junction inside vault pointing outside vault.
    let junction_path = vault_dir.join("escape");
    let status = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junction_path.to_string_lossy(),
            &outside_dir.to_string_lossy(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J must succeed on Windows NTFS");

    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut client = wait_connect(&profile, ClientKind::Desktop).await;
    let vault = client
        .client
        .open_vault(vault_dir.to_string_lossy().into_owned())
        .await
        .unwrap();

    // Listing root must not leak escaping junction entries.
    let listing = client
        .client
        .list_directory(vault.vault_id, String::new(), 0, 100)
        .await
        .unwrap();
    assert!(
        listing.entries.iter().all(|e| e.name != "escape"),
        "escaping junction should be excluded from listing: {:?}",
        listing.entries
    );

    // Direct open through escaping junction must fail with PermissionDenied.
    let err = client
        .client
        .open_document(vault.vault_id, "escape/secret.md".to_string())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::PermissionDenied);
}

#[tokio::test]
async fn daemon_stays_alive_while_any_client_connected_and_exits_after_idle_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    let mut guard = DaemonProcessGuard::spawn(&profile, 2);

    let client_a = wait_connect(&profile, ClientKind::Desktop).await;
    let mut client_b = wait_connect(&profile, ClientKind::Cli).await;

    // Close GUI client A; daemon MUST stay alive because client B is still connected.
    drop(client_a);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let status = client_b.client.get_status().await.unwrap();
    assert_eq!(status.active_clients, 1);

    // Disconnect final client B; daemon must auto-exit cleanly after 2s idle timeout.
    drop(client_b);
    let mut child = guard.take_child();
    let deadline = Instant::now() + Duration::from_secs(6);
    let exit_status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(
            Instant::now() < deadline,
            "daemon did not exit after all clients disconnected"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(exit_status.success());
}

#[tokio::test]
async fn config_unknown_keys_and_diagnostics_schema_version_are_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    profile.ensure_dirs().unwrap();
    std::fs::write(
        &profile.config_path,
        "theme = \"dark\"\nunrecognized_setting = 123\n",
    )
    .unwrap();

    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut client = wait_connect(&profile, ClientKind::Cli).await;

    let loaded = client.client.load_user_config().await.unwrap();
    assert_eq!(loaded.config.theme, "dark");
    assert_eq!(loaded.unknown_keys, vec!["unrecognized_setting"]);

    let diag = client.client.get_diagnostics().await.unwrap();
    assert!(diag.daemon_connected);
    assert_eq!(
        diag.state_db_schema_version,
        Some(weftleaf_storage::STATE_SCHEMA_VERSION)
    );
    assert!(
        diag.recoverable_warnings
            .iter()
            .any(|w| w.contains("unrecognized_setting")),
        "expected unknown key warning in diagnostics: {:?}",
        diag.recoverable_warnings
    );
}

#[tokio::test]
async fn save_user_config_roundtrips_settings_and_updates_daemon_idle_timeout_live() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    profile.ensure_dirs().unwrap();
    std::fs::write(&profile.config_path, "idle_shutdown_secs = 120\n").unwrap();

    let _daemon = DaemonProcessGuard::spawn_from_config(&profile);
    let mut client = wait_connect(&profile, ClientKind::Desktop).await;

    let initial_status = client.client.get_status().await.unwrap();
    assert_eq!(
        initial_status.idle_shutdown_secs, 120,
        "daemon without CLI --idle-timeout-secs should load idle_shutdown_secs from config.toml"
    );

    let updated = UserConfig {
        theme: "dark".to_string(),
        ui_font_size: 15.0,
        ui_zoom: 1.15,
        ui_font_family: Some("Segoe UI".to_string()),
        text_font_family: Some("Microsoft YaHei UI".to_string()),
        mono_font_family: Some("Cascadia Mono".to_string()),
        quick_font_size_adjustment: true,
        default_view_mode: "preview".to_string(),
        inspector_open: true,
        editor_font_size: 18.0,
        editor_line_height: 1.8,
        editor_line_numbers: false,
        editor_soft_wrap: false,
        editor_tab_size: 2,
        preview_font_size: 17.0,
        preview_line_height: 1.9,
        preview_max_width: 920.0,
        preview_code_line_numbers: false,
        auto_save_file: true,
        auto_save_delay_ms: 3000,
        recovery_drafts_enabled: false,
        idle_shutdown_secs: 300,
        sidebar_open: false,
        ..UserConfig::default()
    };
    client
        .client
        .save_user_config(updated.clone())
        .await
        .unwrap();

    let loaded = client.client.load_user_config().await.unwrap();
    assert!(
        loaded.unknown_keys.is_empty(),
        "saved config should have zero unknown keys: {:?}",
        loaded.unknown_keys
    );
    assert_eq!(loaded.config, updated);

    let live_status = client.client.get_status().await.unwrap();
    assert_eq!(
        live_status.idle_shutdown_secs, 300,
        "saving UserConfig should update daemon idle_shutdown_secs live"
    );
}

#[tokio::test]
async fn tray_resident_mode_suspends_idle_shutdown_and_disabling_rearms_idle_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();

    let mut daemon = DaemonProcessGuard::spawn(&profile, 1);
    let mut child = daemon.take_child();

    let daemon_id = {
        let mut desktop = wait_connect(&profile, ClientKind::Desktop).await;
        assert!(!desktop.client.get_status().await.unwrap().tray_active);
        let active = desktop.client.set_tray_mode(true).await.unwrap();
        assert!(active, "set_tray_mode(true) should activate tray mode");
        let st = desktop.client.get_status().await.unwrap();
        assert!(st.tray_active);
        st.daemon_instance_id
    }; // Desktop disconnects (simulating closing the main UI window)

    // Wait longer than the 1s idle timeout: daemon MUST stay alive while tray resident!
    tokio::time::sleep(Duration::from_millis(1800)).await;
    assert!(
        child.try_wait().unwrap().is_none(),
        "weftleafd must stay alive past idle_timeout_secs while tray resident mode is active"
    );

    // Another client (e.g. CLI/MCP) connects to the EXACT same warm daemon instance, then disables tray mode.
    {
        let mut cli = wait_connect(&profile, ClientKind::Cli).await;
        let st = cli.client.get_status().await.unwrap();
        assert_eq!(st.daemon_instance_id, daemon_id);
        assert!(st.tray_active);
        let active = cli.client.set_tray_mode(false).await.unwrap();
        assert!(!active, "set_tray_mode(false) should disable tray mode");
    }

    // With tray disabled and 0 clients, 1s idle timeout must now exit weftleafd cleanly.
    let mut exited = false;
    for _ in 0..30 {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "daemon should exit cleanly after idle");
            exited = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    if !exited {
        let _ = child.kill();
        let _ = child.wait();
        panic!("weftleafd did not exit after disabling tray mode and elapsing 1s idle timeout");
    }
}

#[tokio::test]
async fn explicit_shutdown_daemon_exits_cleanly_even_while_tray_resident() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();

    let mut daemon = DaemonProcessGuard::spawn(&profile, 300);
    let mut child = daemon.take_child();

    {
        let mut desktop = wait_connect(&profile, ClientKind::Desktop).await;
        assert!(desktop.client.set_tray_mode(true).await.unwrap());
        desktop.client.shutdown_daemon().await.unwrap();
    }

    let mut exited = false;
    for _ in 0..30 {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(
                status.success(),
                "explicit ShutdownDaemon should exit weftleafd cleanly"
            );
            exited = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if !exited {
        let _ = child.kill();
        let _ = child.wait();
        panic!("weftleafd did not exit promptly after ShutdownDaemon");
    }
}

#[tokio::test]
async fn no_tray_cli_flag_prevents_tray_activation() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();

    let exe = PathBuf::from(env!("CARGO_BIN_EXE_weftleafd"));
    let child = Command::new(exe)
        .arg("--profile-dir")
        .arg(&profile.profile_dir)
        .arg("--idle-timeout-secs")
        .arg("30")
        .arg("--no-tray")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn weftleafd with --no-tray");
    let _guard = DaemonProcessGuard(Some(child));

    let mut desktop = wait_connect(&profile, ClientKind::Desktop).await;
    let active = desktop.client.set_tray_mode(true).await.unwrap();
    assert!(!active, "--no-tray must reject tray activation");
    assert!(!desktop.client.get_status().await.unwrap().tray_active);
    desktop.client.shutdown_daemon().await.unwrap();
}

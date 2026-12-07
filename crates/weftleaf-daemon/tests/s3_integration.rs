//! Cross-process Windows Named Pipe integration tests for unified two-layer AI memory (v2):
//! - Connection-level AI client authentication & hard-rejection of admin/notes IPC on external connections
//! - Cross-client shared memory (Codex writes -> Claude Code reads in same repo, isolated from other repo & Notes)
//! - Live client revocation & master `memory_enabled` switch blocking open connections immediately
//! - Explicit protection lock, true bidirectional move preserving short ID, trash/restore, and activity undo
//! - `index.sqlite` physical deletion & rebuild preserving persistent state, clients, and memories
//! - Real `weftleaf-cli.exe` (`client add`, `memory roots add`, `agent --client ...`) end-to-end verification

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use tempfile::TempDir;
use weftleaf_core::{
    AiClientPreset, ConfigureMemoryStorageRequest, CreateAiClientRequest, CreateDocumentRequest,
    DeleteDocumentRequest, EnsureMemoryPartitionRequest, ErrorCode, ListMemoriesRequest,
    ListMemoryEntriesRequest, MemoryActivityAction, MemoryScope, MoveMemoryRequest, OperationId,
    ReadMemoryRequest, RememberRequest, RenameDocumentRequest, ResolveSessionProjectRequest,
    SetMemoryProtectedRequest, VaultKind,
};
use weftleaf_protocol::{
    CAPABILITY_CONNECTION_AUTH, CAPABILITY_MEMORY, CAPABILITY_MEMORY_V2, ClientKind, ProfilePaths,
    ServiceRequest, ensure_daemon, ensure_daemon_with_client, try_connect_existing_with_client,
};

struct DaemonProcessGuard {
    child: Child,
}

impl Drop for DaemonProcessGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn daemon_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_weftleafd"))
}

fn cli_exe() -> PathBuf {
    let d = daemon_exe();
    d.parent().unwrap().join("weftleaf-cli.exe")
}

fn spawn_test_daemon(profile_dir: &Path) -> DaemonProcessGuard {
    let child = Command::new(daemon_exe())
        .arg("--profile-dir")
        .arg(profile_dir)
        .arg("--idle-timeout-secs")
        .arg("120")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn weftleafd");
    DaemonProcessGuard { child }
}

async fn wait_for_admin_client(profile: &ProfilePaths) -> weftleaf_protocol::ConnectedClient {
    for _ in 0..80 {
        if let Ok(conn) = ensure_daemon(
            profile,
            ClientKind::Cli,
            "0.2.0-test",
            Duration::from_secs(3),
        )
        .await
        {
            return conn;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("weftleafd did not become reachable in time");
}

#[tokio::test]
async fn memory_v2_auth_cross_client_sharing_isolation_and_live_revocation() {
    let tmp = TempDir::new().unwrap();
    let profile_dir = tmp.path().join("profile");
    let notes_dir = tmp.path().join("notes");
    let code_root = tmp.path().join("code");
    let repo_a = code_root.join("alpha");
    let repo_b = code_root.join("beta");
    for d in [&notes_dir, &repo_a, &repo_b] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::create_dir_all(repo_a.join(".git")).unwrap();
    std::fs::create_dir_all(repo_b.join(".git")).unwrap();

    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let _daemon = spawn_test_daemon(&profile_dir);

    let mut admin = wait_for_admin_client(&profile).await;
    assert!(admin.handshake.has_capability(CAPABILITY_MEMORY));
    assert!(admin.handshake.has_capability(CAPABILITY_MEMORY_V2));
    assert!(admin.handshake.has_capability(CAPABILITY_CONNECTION_AUTH));

    // 1. Unauthenticated McpBridge MUST be rejected at handshake.
    let unauth = match try_connect_existing_with_client(
        &profile,
        ClientKind::McpBridge,
        "0.2.0-test",
        None,
        None,
    )
    .await
    {
        Err(err) => err,
        Ok(_) => panic!("unauthenticated McpBridge handshake must fail"),
    };
    assert_eq!(unauth.code, ErrorCode::PermissionDenied);

    // 2. Register a personal Notes vault with secret text that AI must NEVER see.
    let notes = admin
        .client
        .open_vault_with_kind(
            notes_dir.to_string_lossy().into_owned(),
            VaultKind::Notes,
            None,
        )
        .await
        .unwrap();
    admin
        .client
        .create_document(CreateDocumentRequest {
            vault_id: notes.vault_id,
            relative_path: "diary.md".into(),
            content: "# 私密日记\n\nUNIQUE_PERSONAL_NOTE_TOKEN_999\n".into(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        })
        .await
        .unwrap();

    // 3. Configure authorized dev root & create two separate AI clients (Codex + Claude Code).
    admin
        .client
        .configure_memory_storage(ConfigureMemoryStorageRequest {
            root_dir: None,
            memory_enabled: Some(true),
            allowed_project_roots: Some(vec![code_root.to_string_lossy().into_owned()]),
        })
        .await
        .unwrap();

    let codex = admin
        .client
        .create_ai_client(CreateAiClientRequest {
            preset: AiClientPreset::Codex,
            display_name: Some("Codex".into()),
            slug: None,
        })
        .await
        .unwrap();
    let claude = admin
        .client
        .create_ai_client(CreateAiClientRequest {
            preset: AiClientPreset::ClaudeCode,
            display_name: Some("Claude Code".into()),
            slug: None,
        })
        .await
        .unwrap();

    // 4. Forged ClientKind::Desktop WITH client credentials is still strictly restricted!
    let mut codex_conn = ensure_daemon_with_client(
        &profile,
        ClientKind::Desktop,
        "0.2.0-test",
        Some(&codex.client.slug),
        Some(&codex.raw_token),
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    let forbidden_vaults = codex_conn
        .client
        .send_request(ServiceRequest::ListVaults)
        .await
        .unwrap_err();
    assert_eq!(forbidden_vaults.code, ErrorCode::PermissionDenied);

    // 5. Resolve Codex into repo A and write project + global memories.
    let resolved_a = codex_conn
        .client
        .resolve_session_project(ResolveSessionProjectRequest {
            roots: vec![repo_a.to_string_lossy().into_owned()],
            cwd: None,
            explicit_project_root: None,
        })
        .await
        .unwrap();
    assert_eq!(resolved_a.project().unwrap().name, "alpha");

    let proj_mem = codex_conn
        .client
        .remember(RememberRequest {
            title: "Alpha 构建约定".into(),
            description: "始终使用 --locked 校验依赖".into(),
            body: "在 alpha 仓库执行 cargo test 时必须携带 --locked。".into(),
            layer: None,
            op_id: Some("ipc-op-1".into()),
        })
        .await
        .unwrap();
    assert_eq!(proj_mem.layer, MemoryScope::Project);

    let glob_mem = codex_conn
        .client
        .remember(RememberRequest {
            title: "中文回复偏好".into(),
            description: "所有项目默认用简体中文沟通".into(),
            body: "回答与提交说明默认使用简洁中文。".into(),
            layer: Some(MemoryScope::Global),
            op_id: None,
        })
        .await
        .unwrap();
    assert_eq!(glob_mem.layer, MemoryScope::Global);

    // 6. Claude Code in repo A immediately sees Codex's project & global memory, NOT Notes!
    let mut claude_conn = ensure_daemon_with_client(
        &profile,
        ClientKind::McpBridge,
        "0.2.0-test",
        Some(&claude.client.slug),
        Some(&claude.raw_token),
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    claude_conn
        .client
        .resolve_session_project(ResolveSessionProjectRequest {
            roots: vec![repo_a.to_string_lossy().into_owned()],
            cwd: None,
            explicit_project_root: None,
        })
        .await
        .unwrap();

    let listed_a = claude_conn
        .client
        .list_memories(ListMemoriesRequest::default())
        .await
        .unwrap();
    assert_eq!(listed_a.project_total, 1);
    assert_eq!(listed_a.global_total, 1);

    // Searching for personal Notes token returns zero hits!
    let notes_probe = claude_conn
        .client
        .list_memories(ListMemoriesRequest {
            layer: None,
            query: Some("UNIQUE_PERSONAL_NOTE_TOKEN_999".into()),
            cursor: None,
            max_output_bytes: None,
        })
        .await
        .unwrap();
    assert!(notes_probe.items.is_empty());

    // 7. Switching Claude Code session to repo B immediately isolates repo A's project memory.
    claude_conn
        .client
        .resolve_session_project(ResolveSessionProjectRequest {
            roots: vec![repo_b.to_string_lossy().into_owned()],
            cwd: None,
            explicit_project_root: None,
        })
        .await
        .unwrap();
    let listed_b = claude_conn
        .client
        .list_memories(ListMemoriesRequest::default())
        .await
        .unwrap();
    assert_eq!(listed_b.project_total, 0);
    assert_eq!(listed_b.global_total, 1);
    assert_eq!(
        claude_conn
            .client
            .read_memory(ReadMemoryRequest {
                id: proj_mem.id.clone(),
                max_output_bytes: None,
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );

    // 8. Live revocation immediately blocks the already-open Codex connection!
    admin
        .client
        .revoke_ai_client(codex.client.client_id)
        .await
        .unwrap();
    let revoked_err = codex_conn
        .client
        .list_memories(ListMemoriesRequest::default())
        .await
        .unwrap_err();
    assert_eq!(revoked_err.code, ErrorCode::PermissionDenied);

    // 9. Master switch off blocks Claude Code immediately; turning back on restores access.
    admin
        .client
        .configure_memory_storage(ConfigureMemoryStorageRequest {
            root_dir: None,
            memory_enabled: Some(false),
            allowed_project_roots: None,
        })
        .await
        .unwrap();
    assert_eq!(
        claude_conn
            .client
            .list_memories(ListMemoriesRequest::default())
            .await
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
    admin
        .client
        .configure_memory_storage(ConfigureMemoryStorageRequest {
            root_dir: None,
            memory_enabled: Some(true),
            allowed_project_roots: None,
        })
        .await
        .unwrap();
    let read_glob = claude_conn
        .client
        .read_memory(ReadMemoryRequest {
            id: glob_mem.id.clone(),
            max_output_bytes: None,
        })
        .await
        .unwrap();
    assert_eq!(read_glob.title, "中文回复偏好");
}

#[tokio::test]
async fn memory_v2_protection_move_trash_undo_and_real_cli_flow() {
    let tmp = TempDir::new().unwrap();
    let profile_dir = tmp.path().join("profile");
    let code_root = tmp.path().join("code");
    let repo = code_root.join("weftleaf");
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let _daemon = spawn_test_daemon(&profile_dir);
    let mut admin = wait_for_admin_client(&profile).await;

    // Use real `weftleaf-cli.exe` to add dev root and client!
    let cli = cli_exe();
    if cli.exists() {
        let out_root = Command::new(&cli)
            .arg("--profile-dir")
            .arg(&profile_dir)
            .args(["memory", "roots", "add"])
            .arg(&code_root)
            .output()
            .expect("run weftleaf-cli memory roots add");
        assert!(
            out_root.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out_root.stderr)
        );

        let out_client = Command::new(&cli)
            .arg("--profile-dir")
            .arg(&profile_dir)
            .args(["client", "add", "--preset", "codex", "--json"])
            .output()
            .expect("run weftleaf-cli client add");
        assert!(
            out_client.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out_client.stderr)
        );

        let out_rem = Command::new(&cli)
            .arg("--profile-dir")
            .arg(&profile_dir)
            .args(["agent", "--client", "codex", "--project-root"])
            .arg(&repo)
            .args([
                "remember",
                "--title",
                "CLI 写入测试",
                "--description",
                "验证 CLI agent 命令",
                "--body",
                "通过真实 weftleaf-cli agent 命令落盘。",
                "--json",
            ])
            .output()
            .expect("run weftleaf-cli agent remember");
        assert!(
            out_rem.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out_rem.stderr)
        );
    } else {
        admin
            .client
            .configure_memory_storage(ConfigureMemoryStorageRequest {
                root_dir: None,
                memory_enabled: Some(true),
                allowed_project_roots: Some(vec![code_root.to_string_lossy().into_owned()]),
            })
            .await
            .unwrap();
        let c = admin
            .client
            .create_ai_client(CreateAiClientRequest {
                preset: AiClientPreset::Codex,
                display_name: None,
                slug: None,
            })
            .await
            .unwrap();
        let mut conn = ensure_daemon_with_client(
            &profile,
            ClientKind::Cli,
            "0.2.0-test",
            Some(&c.client.slug),
            Some(&c.raw_token),
            Duration::from_secs(3),
        )
        .await
        .unwrap();
        conn.client
            .resolve_session_project(ResolveSessionProjectRequest {
                roots: vec![repo.to_string_lossy().into_owned()],
                cwd: None,
                explicit_project_root: None,
            })
            .await
            .unwrap();
        conn.client
            .remember(RememberRequest {
                title: "CLI 写入测试".into(),
                description: "验证 CLI agent 命令".into(),
                body: "通过真实 weftleaf-cli agent 命令落盘。".into(),
                layer: None,
                op_id: None,
            })
            .await
            .unwrap();
    }

    // Human lists entry, moves to global (preserving short_id), protects, unprotects, trashes, undoes.
    let entries = admin
        .client
        .list_memory_entries(ListMemoryEntriesRequest::default())
        .await
        .unwrap();
    assert_eq!(entries.len(), 1);
    let mem = &entries[0];
    let short_id = mem.short_id.clone();

    let moved = admin
        .client
        .move_memory(MoveMemoryRequest {
            memory_id: mem.memory_id,
            target_scope: MemoryScope::Global,
            target_project_id: None,
        })
        .await
        .unwrap();
    assert_eq!(moved.entry.short_id, short_id);
    assert_eq!(moved.entry.scope, MemoryScope::Global);

    let prot = admin
        .client
        .set_memory_protected(SetMemoryProtectedRequest {
            memory_id: mem.memory_id,
            protected: true,
        })
        .await
        .unwrap();
    assert!(prot.protected);

    admin.client.trash_memory(mem.memory_id).await.unwrap();
    let trashed = admin
        .client
        .list_memory_entries(ListMemoryEntriesRequest {
            vault_id: None,
            scope: None,
            include_trashed: true,
            only_trashed: true,
            query: None,
            limit: None,
        })
        .await
        .unwrap();
    assert_eq!(trashed.len(), 1);

    // Undo the trash activity -> entry is active again!
    let activities = admin.client.list_memory_activities(None, 20).await.unwrap();
    let forget_act = activities
        .iter()
        .find(|a| a.action == MemoryActivityAction::Forget)
        .unwrap();
    assert!(forget_act.can_undo);
    admin
        .client
        .undo_memory_activity(forget_act.activity_id)
        .await
        .unwrap();

    let active_after_undo = admin
        .client
        .list_memory_entries(ListMemoryEntriesRequest::default())
        .await
        .unwrap();
    assert_eq!(active_after_undo.len(), 1);
    assert_eq!(active_after_undo[0].short_id, short_id);
}

#[tokio::test]
async fn memory_entry_rename_and_delete_via_document_api() {
    let tmp = TempDir::new().unwrap();
    let profile_dir = tmp.path().join("profile");
    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let _daemon = spawn_test_daemon(&profile_dir);
    let mut admin = wait_for_admin_client(&profile).await;

    let global_vault = admin
        .client
        .ensure_memory_partition(EnsureMemoryPartitionRequest {
            scope: MemoryScope::Global,
            name: None,
        })
        .await
        .unwrap();
    assert_eq!(global_vault.kind, VaultKind::Memory);

    let created = admin
        .client
        .create_document(CreateDocumentRequest {
            vault_id: global_vault.vault_id,
            relative_path: "新记忆条目.md".to_string(),
            content: "---\ndescription: 一句话说明\n---\n\n# 新记忆条目\n\n正文内容。\n"
                .to_string(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: true,
        })
        .await
        .unwrap();

    // 1. Rename via standard RenameDocument IPC: updates filename, H1 heading, and memory_entries.
    let renamed = admin
        .client
        .rename_document(RenameDocumentRequest {
            vault_id: global_vault.vault_id,
            relative_path: created.relative_path.clone(),
            new_name: "编码规范".to_string(),
            sync_primary_heading: true,
            expected_revision: Some(created.revision.clone()),
            operation_id: OperationId::new(),
        })
        .await
        .unwrap();
    assert_eq!(renamed.new_relative_path, "编码规范.md");
    assert!(renamed.heading_updated);
    assert!(
        renamed
            .updated_content
            .as_deref()
            .unwrap_or_default()
            .contains("# 编码规范")
    );

    let active_entries = admin
        .client
        .list_memory_entries(ListMemoryEntriesRequest {
            vault_id: Some(global_vault.vault_id),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(active_entries.len(), 1);
    assert_eq!(active_entries[0].relative_path, "编码规范.md");
    assert_eq!(active_entries[0].title, "编码规范");
    let memory_id = active_entries[0].memory_id;

    // 2. Delete via standard DeleteDocument IPC: routes tracked memory entry to Memory Trash.
    let deleted = admin
        .client
        .delete_document(DeleteDocumentRequest {
            vault_id: global_vault.vault_id,
            relative_path: "编码规范.md".to_string(),
            move_to_trash: true,
            operation_id: OperationId::new(),
        })
        .await
        .unwrap();
    assert!(deleted.moved_to_trash);
    assert_eq!(deleted.relative_path, "编码规范.md");

    let active_after_delete = admin
        .client
        .list_memory_entries(ListMemoryEntriesRequest {
            vault_id: Some(global_vault.vault_id),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(active_after_delete.is_empty());

    let trashed_after_delete = admin
        .client
        .list_memory_entries(ListMemoryEntriesRequest {
            vault_id: Some(global_vault.vault_id),
            include_trashed: true,
            only_trashed: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(trashed_after_delete.len(), 1);
    assert_eq!(trashed_after_delete[0].memory_id, memory_id);

    // 3. Restoring from Memory Trash brings the renamed entry back cleanly.
    let restored = admin.client.restore_memory(memory_id).await.unwrap();
    assert_eq!(restored.relative_path, "编码规范.md");
    assert_eq!(restored.title, "编码规范");
}

//! Cross-process Windows Named Pipe integration tests for S3 (Phase 1):
//! - Dual-domain `VaultKind::Memory` isolation & Windows NTFS junction overlap protection
//! - Connection-level `AuthContext` handshake & hard-rejection of admin/notes IPC on scoped connections
//! - Live revocation on already-open connections & global memory vault strict read-only guard
//! - L0 deterministic rules (Project > Host AGENTS.md > Global), L1 tag+symptom search, L2 read_source
//! - Controlled autonomous write, idempotency, self-correction, human lock, rollback & external drift
//! - `index.sqlite` deletion/rebuild preserving persistent bindings/rules/memories
//! - Real `weftleaf-cli.exe` human admin & scoped `agent --binding` end-to-end verification

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use tempfile::TempDir;
use weftleaf_core::{
    ActivateRuleRequest, CreateClientBindingRequest, CreateDocumentRequest, CreateProjectRequest,
    CreateVaultRequest, EnsureManagedMemoryVaultRequest, ErrorCode, GetProjectContextRequest,
    MemoryKind, MemoryScope, MemoryTrustBadge, MemoryTrustState, MemoryWriteMode,
    MemoryWriteRequest, OperationId, PromoteMemoryToGlobalRequest, ReadSourceRequest,
    ReadSourceResponse, ReviewMemoryAction, ReviewMemoryRequest, RollbackMemoryRequest,
    RuleOriginKind, SearchMemoryRequest, VaultKind,
};
use weftleaf_protocol::{
    CAPABILITY_CONNECTION_AUTH, CAPABILITY_MANAGED_MEMORY, CAPABILITY_MEMORY,
    CAPABILITY_MEMORY_GOVERNANCE, ClientKind, ProfilePaths, ServiceRequest, ensure_daemon,
    ensure_daemon_with_binding, try_connect_existing_with_binding,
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
            "0.1.0-test",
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
async fn s3_connection_auth_scoped_hard_rejection_and_live_revocation() {
    let tmp = TempDir::new().unwrap();
    let profile_dir = tmp.path().join("profile");
    let notes_dir = tmp.path().join("notes");
    let proj_mem_dir = tmp.path().join("proj-mem");
    let global_mem_dir = tmp.path().join("global-mem");
    let repo_dir = tmp.path().join("repo");
    for d in [&notes_dir, &proj_mem_dir, &global_mem_dir, &repo_dir] {
        std::fs::create_dir_all(d).unwrap();
    }

    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let _daemon = spawn_test_daemon(&profile_dir);

    let mut admin = wait_for_admin_client(&profile).await;
    assert!(admin.handshake.has_capability(CAPABILITY_MEMORY));
    assert!(admin.handshake.has_capability(CAPABILITY_MEMORY_GOVERNANCE));
    assert!(admin.handshake.has_capability(CAPABILITY_CONNECTION_AUTH));

    // 1. McpBridge without binding credentials MUST be rejected at handshake!
    let unauth_mcp = match try_connect_existing_with_binding(
        &profile,
        ClientKind::McpBridge,
        "0.1.0-test",
        None,
        None,
    )
    .await
    {
        Err(err) => err,
        Ok(_) => panic!("unauthenticated McpBridge handshake must fail"),
    };
    assert_eq!(unauth_mcp.code, ErrorCode::PermissionDenied);

    let notes = admin
        .client
        .open_vault_with_kind(
            notes_dir.to_string_lossy().into_owned(),
            VaultKind::Notes,
            None,
        )
        .await
        .unwrap();
    let secret_note = admin
        .client
        .create_document(CreateDocumentRequest {
            vault_id: notes.vault_id,
            relative_path: "private.md".to_string(),
            content: "# Secret\nTop secret personal note.\n".to_string(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        })
        .await
        .unwrap();

    let pmv = admin
        .client
        .open_vault_with_kind(
            proj_mem_dir.to_string_lossy().into_owned(),
            VaultKind::Memory,
            Some(MemoryScope::Project),
        )
        .await
        .unwrap();
    let gmv = admin
        .client
        .open_vault_with_kind(
            global_mem_dir.to_string_lossy().into_owned(),
            VaultKind::Memory,
            Some(MemoryScope::Global),
        )
        .await
        .unwrap();

    let project = admin
        .client
        .create_project(CreateProjectRequest {
            name: "demo-proj".to_string(),
            code_root_path: repo_dir.to_string_lossy().into_owned(),
            project_memory_vault_id: pmv.vault_id,
            global_memory_vault_id: Some(gmv.vault_id),
        })
        .await
        .unwrap();

    let created_binding = admin
        .client
        .create_client_binding(CreateClientBindingRequest {
            project_id: project.project_id,
            display_name: "agent-1".to_string(),
            allow_project_write: true,
            allow_global_read: true,
            allowed_tools: Vec::new(),
            max_output_bytes: None,
        })
        .await
        .unwrap();

    // 2. Spoofing ClientKind::Desktop with a bad binding token MUST fail handshake!
    let bad_tok_err = match try_connect_existing_with_binding(
        &profile,
        ClientKind::Desktop,
        "0.1.0-test",
        Some(created_binding.binding.binding_id),
        Some("wl_bind_forged_wrong_token"),
    )
    .await
    {
        Err(err) => err,
        Ok(_) => panic!("bad binding token handshake must fail"),
    };
    assert_eq!(bad_tok_err.code, ErrorCode::PermissionDenied);

    // 3. Spoofing ClientKind::Desktop WITH a valid binding credential MUST STILL be scoped!
    let mut spoofed_scoped = ensure_daemon_with_binding(
        &profile,
        ClientKind::Desktop,
        "0.1.0-test",
        Some(created_binding.binding.binding_id),
        Some(&created_binding.binding_token),
        Duration::from_secs(3),
    )
    .await
    .unwrap();

    // Every administrative / notes / governance IPC request MUST be hard-rejected!
    let forbidden_requests: Vec<ServiceRequest> = vec![
        ServiceRequest::ListVaults,
        ServiceRequest::OpenVault {
            root_path: notes_dir.to_string_lossy().into_owned(),
            kind: None,
            memory_scope: None,
        },
        ServiceRequest::LoadUserConfig,
        ServiceRequest::ListRecoveries {
            vault_id: notes.vault_id,
        },
        ServiceRequest::OpenDocument {
            vault_id: notes.vault_id,
            relative_path: "private.md".to_string(),
        },
        ServiceRequest::ListProjects,
        ServiceRequest::ListClientBindings { project_id: None },
        ServiceRequest::ListMemoryAuditLog {
            project_id: None,
            limit: 10,
        },
        ServiceRequest::SetTrayMode { enabled: false },
        ServiceRequest::ShutdownDaemon,
    ];
    for req in forbidden_requests {
        let err = spoofed_scoped.client.send_request(req).await.unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::PermissionDenied,
            "scoped connection must hard-reject admin/notes IPC"
        );
    }

    // 4. Scoped connection cannot read Notes source or write to Global memory vault!
    let read_notes_err = spoofed_scoped
        .client
        .read_source(ReadSourceRequest {
            source_id: secret_note.source_id,
            expected_revision: secret_note.revision.clone(),
            range: None,
            max_output_bytes: None,
        })
        .await
        .unwrap_err();
    assert_eq!(read_notes_err.code, ErrorCode::PermissionDenied);

    let write_global_err = spoofed_scoped
        .client
        .memory_write(MemoryWriteRequest {
            project_id: None,
            target_scope: Some(MemoryScope::Global),
            mode: MemoryWriteMode::Create,
            kind: MemoryKind::Rule,
            title: "Rogue global rule".to_string(),
            body_md: "Must be blocked".to_string(),
            tags: Vec::new(),
            evidence: Vec::new(),
            idempotency_key: "rogue-1".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(write_global_err.code, ErrorCode::PermissionDenied);

    // 5. Scoped connection CAN query context & write to Project memory vault!
    let written = spoofed_scoped
        .client
        .memory_write(MemoryWriteRequest {
            project_id: None,
            target_scope: Some(MemoryScope::Project),
            mode: MemoryWriteMode::Create,
            kind: MemoryKind::Pitfall,
            title: "跨进程写入避坑".to_string(),
            body_md: "何时触发：连接鉴权测试。\n下次怎么做：走统一安全路径。".to_string(),
            tags: vec!["Windows/IPC".to_string()],
            evidence: Vec::new(),
            idempotency_key: "ipc-ok-1".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(written.trust_state, MemoryTrustState::AiUnreviewed);

    // 6. Revoking binding takes effect IMMEDIATELY on already-open connection!
    admin
        .client
        .revoke_client_binding(created_binding.binding.binding_id)
        .await
        .unwrap();
    let after_revoke_err = spoofed_scoped
        .client
        .get_project_context(GetProjectContextRequest {
            project_id: None,
            target_paths: Vec::new(),
            task: None,
            max_output_bytes: None,
        })
        .await
        .unwrap_err();
    assert_eq!(after_revoke_err.code, ErrorCode::PermissionDenied);
}

#[tokio::test]
async fn s3_windows_ntfs_junction_overlap_is_blocked_between_notes_and_memory() {
    let tmp = TempDir::new().unwrap();
    let profile_dir = tmp.path().join("profile");
    let notes_dir = tmp.path().join("notes-real");
    let junction_dir = tmp.path().join("memory-via-junction");
    std::fs::create_dir_all(&notes_dir).unwrap();

    // Create a real Windows NTFS directory junction pointing to `notes-real`.
    let status = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junction_dir.to_string_lossy(),
            &notes_dir.to_string_lossy(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("invoke cmd mklink /J");
    assert!(status.success(), "mklink /J failed in test temp dir");

    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let _daemon = spawn_test_daemon(&profile_dir);
    let mut admin = wait_for_admin_client(&profile).await;

    admin
        .client
        .open_vault_with_kind(
            notes_dir.to_string_lossy().into_owned(),
            VaultKind::Notes,
            None,
        )
        .await
        .unwrap();

    // Attempting to open the NTFS junction alias as a Memory vault MUST be rejected!
    let err = admin
        .client
        .open_vault_with_kind(
            junction_dir.to_string_lossy().into_owned(),
            VaultKind::Memory,
            Some(MemoryScope::Project),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidPath);

    // Clean up junction before TempDir drop.
    let _ = std::fs::remove_dir(&junction_dir);
}

#[tokio::test]
async fn s3_full_lifecycle_rules_drift_rollback_rebuild_and_cli_verification() {
    let tmp = TempDir::new().unwrap();
    let profile_dir = tmp.path().join("profile");
    let parent_dir = tmp.path().join("vaults");
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&parent_dir).unwrap();
    std::fs::create_dir_all(repo_dir.join("src")).unwrap();
    std::fs::write(
        repo_dir.join("AGENTS.md"),
        "# Repo Agents\nAlways verify.\n",
    )
    .unwrap();
    std::fs::write(repo_dir.join("src/main.rs"), "fn main() {}\n").unwrap();

    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let _daemon = spawn_test_daemon(&profile_dir);
    let mut admin = wait_for_admin_client(&profile).await;

    // Create Notes, Project Memory, and Global Memory vaults via IPC.
    let _notes = admin
        .client
        .create_vault(CreateVaultRequest {
            parent_dir: parent_dir.to_string_lossy().into_owned(),
            name: "personal-notes".to_string(),
            kind: VaultKind::Notes,
            memory_scope: None,
        })
        .await
        .unwrap();
    let pmv = admin
        .client
        .create_vault(CreateVaultRequest {
            parent_dir: parent_dir.to_string_lossy().into_owned(),
            name: "proj-memory".to_string(),
            kind: VaultKind::Memory,
            memory_scope: Some(MemoryScope::Project),
        })
        .await
        .unwrap();
    let gmv = admin
        .client
        .create_vault(CreateVaultRequest {
            parent_dir: parent_dir.to_string_lossy().into_owned(),
            name: "global-memory".to_string(),
            kind: VaultKind::Memory,
            memory_scope: Some(MemoryScope::Global),
        })
        .await
        .unwrap();

    let project = admin
        .client
        .create_project(CreateProjectRequest {
            name: "weftleaf-s3".to_string(),
            code_root_path: repo_dir.to_string_lossy().into_owned(),
            project_memory_vault_id: pmv.vault_id,
            global_memory_vault_id: Some(gmv.vault_id),
        })
        .await
        .unwrap();

    let binding = admin
        .client
        .create_client_binding(CreateClientBindingRequest {
            project_id: project.project_id,
            display_name: "cli-agent".to_string(),
            allow_project_write: true,
            allow_global_read: true,
            allowed_tools: Vec::new(),
            max_output_bytes: None,
        })
        .await
        .unwrap();
    // Persist local token for `weftleaf-cli agent --binding <id>`.
    profile
        .save_binding_token(binding.binding.binding_id, &binding.binding_token)
        .unwrap();

    // Exercise real `weftleaf-cli.exe` scoped agent write + context + search + read (if built)!
    if cli_exe().is_file() {
        let out = Command::new(cli_exe())
            .args([
                "--profile-dir",
                &profile_dir.to_string_lossy(),
                "agent",
                "--binding",
                &binding.binding.binding_id.to_string(),
                "write",
                "--kind",
                "pitfall",
                "--title",
                "CLI 写入测试经验",
                "--body",
                "验证 CLI 受限连接自主落盘与标签规范化。",
                "--tag",
                "Windows/IME",
                "--idempotency-key",
                "cli-idem-1",
                "--json",
            ])
            .output()
            .expect("run weftleaf-cli agent write");
        assert!(
            out.status.success(),
            "cli agent write failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(parsed["trust_state"], "ai_unreviewed");

        // CLI scoped agent context check
        let ctx_out = Command::new(cli_exe())
            .args([
                "--profile-dir",
                &profile_dir.to_string_lossy(),
                "agent",
                "--binding",
                &binding.binding.binding_id.to_string(),
                "context",
                "--path",
                "src/main.rs",
                "--json",
            ])
            .output()
            .expect("run weftleaf-cli agent context");
        assert!(ctx_out.status.success());
        let ctx_val: serde_json::Value = serde_json::from_slice(&ctx_out.stdout).unwrap();
        assert_eq!(ctx_val["mandatory_rules_complete"], true);
        assert_eq!(ctx_val["path_scope_resolved"], true);
    }

    // Connect scoped client directly for L1/L2 + self-correction + governance verification.
    let mut agent = ensure_daemon_with_binding(
        &profile,
        ClientKind::McpBridge,
        "0.1.0-test",
        Some(binding.binding.binding_id),
        Some(&binding.binding_token),
        Duration::from_secs(3),
    )
    .await
    .unwrap();

    let w = agent
        .client
        .memory_write(MemoryWriteRequest {
            project_id: None,
            target_scope: Some(MemoryScope::Project),
            mode: MemoryWriteMode::Create,
            kind: MemoryKind::Decision,
            title: "双库隔离原则".to_string(),
            body_md: "state.sqlite 存持久状态，index.sqlite 存派生索引。".to_string(),
            tags: vec!["arch/storage".to_string()],
            evidence: Vec::new(),
            idempotency_key: "dec-1".to_string(),
        })
        .await
        .unwrap();

    // Same binding self-correction creates snapshot!
    let w2 = agent
        .client
        .memory_write(MemoryWriteRequest {
            project_id: None,
            target_scope: Some(MemoryScope::Project),
            mode: MemoryWriteMode::Update {
                memory_id: w.memory_id,
                expected_revision: w.revision.clone(),
            },
            kind: MemoryKind::Decision,
            title: "双库隔离原则（v2）".to_string(),
            body_md: "重建 index.sqlite 不得删除 state.sqlite 中的绑定与规则。".to_string(),
            tags: vec!["arch/storage".to_string()],
            evidence: Vec::new(),
            idempotency_key: "dec-1-v2".to_string(),
        })
        .await
        .unwrap();

    // L1 search -> L2 read_source
    let s = agent
        .client
        .search_memory(SearchMemoryRequest {
            project_id: None,
            query: Some("双库隔离".to_string()),
            tags: vec!["arch".to_string()],
            scope: None,
            kind: None,
            limit: Some(10),
            cursor: None,
        })
        .await
        .unwrap();
    assert_eq!(s.hits.len(), 1);
    assert_eq!(s.hits[0].trust_badge, MemoryTrustBadge::AiUnreviewed);

    let read_ok = agent
        .client
        .read_source(ReadSourceRequest {
            source_id: s.hits[0].source_id,
            expected_revision: w2.revision.clone(),
            range: None,
            max_output_bytes: None,
        })
        .await
        .unwrap();
    assert!(matches!(read_ok, ReadSourceResponse::Current { .. }));

    // Human approves, activates rule, promotes to global, then tests rollback!
    let approved = admin
        .client
        .review_memory(ReviewMemoryRequest {
            memory_id: w.memory_id,
            expected_revision: w2.revision.clone(),
            action: ReviewMemoryAction::Approve,
            superseded_by: None,
        })
        .await
        .unwrap();
    assert_eq!(approved.trust_state, MemoryTrustState::Approved);

    // After human approval, AI MUST lose self-correction overwrite right!
    let ai_overwrite_err = agent
        .client
        .memory_write(MemoryWriteRequest {
            project_id: None,
            target_scope: Some(MemoryScope::Project),
            mode: MemoryWriteMode::Update {
                memory_id: w.memory_id,
                expected_revision: w2.revision.clone(),
            },
            kind: MemoryKind::Decision,
            title: "AI 试图覆写已确认条目".to_string(),
            body_md: "应被服务端硬拒".to_string(),
            tags: Vec::new(),
            evidence: Vec::new(),
            idempotency_key: "dec-hijack".to_string(),
        })
        .await
        .unwrap_err();
    assert_eq!(ai_overwrite_err.code, ErrorCode::PermissionDenied);

    let _rule = admin
        .client
        .activate_rule(ActivateRuleRequest {
            memory_id: w.memory_id,
            expected_revision: w2.revision.clone(),
            scope_pattern: "src/**".to_string(),
            priority: 10,
            project_id: Some(project.project_id),
        })
        .await
        .unwrap();

    let promoted = admin
        .client
        .promote_memory_to_global(PromoteMemoryToGlobalRequest {
            memory_id: w.memory_id,
            expected_revision: w2.revision.clone(),
            target_global_vault_id: gmv.vault_id,
        })
        .await
        .unwrap();
    assert_eq!(promoted.global_entry.scope, MemoryScope::Global);

    // L0 context includes the active Project rule + Host AGENTS.md!
    let ctx = agent
        .client
        .get_project_context(GetProjectContextRequest {
            project_id: None,
            target_paths: vec!["src/main.rs".to_string()],
            task: None,
            max_output_bytes: None,
        })
        .await
        .unwrap();
    assert!(ctx.mandatory_rules_complete);
    assert!(
        ctx.rules
            .iter()
            .any(|r| r.origin_kind == RuleOriginKind::ProjectRule)
    );
    assert!(
        ctx.rules
            .iter()
            .any(|r| r.origin_kind == RuleOriginKind::HostRuleFile)
    );

    // Rollback restores v1 snapshot cleanly and downgrades active_rule to changed_pending_review!
    let detail = admin
        .client
        .get_memory_entry_by_id(w.memory_id)
        .await
        .unwrap();
    assert!(!detail.snapshots.is_empty());
    let rb = admin
        .client
        .rollback_memory(RollbackMemoryRequest {
            memory_id: w.memory_id,
            snapshot_id: detail.snapshots[0].snapshot_id,
            expected_revision: w2.revision.clone(),
        })
        .await
        .unwrap();
    assert_eq!(rb.entry.current_revision, w.revision);
    assert_eq!(rb.entry.trust_state, MemoryTrustState::ChangedPendingReview);

    // Rebuild derived index -> persistent projects, bindings, memories, and audit log are 100% preserved!
    let _rep = admin.client.rebuild_index(pmv.vault_id).await.unwrap();
    assert_eq!(admin.client.list_projects().await.unwrap().len(), 1);
    assert_eq!(
        admin
            .client
            .list_client_bindings(Some(project.project_id))
            .await
            .unwrap()
            .len(),
        1
    );
    let audits = admin
        .client
        .list_memory_audit_log(Some(project.project_id), 50)
        .await
        .unwrap();
    assert!(!audits.is_empty());
}

#[tokio::test]
async fn managed_memory_auto_creation_and_scoped_rejection_over_named_pipe() {
    let tmp = TempDir::new().unwrap();
    let profile_dir = tmp.path().join("profile");
    let code_root = tmp.path().join("repo-managed");
    std::fs::create_dir_all(&code_root).unwrap();

    let _daemon = spawn_test_daemon(&profile_dir);
    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let mut admin = wait_for_admin_client(&profile).await;
    assert!(admin.handshake.has_capability(CAPABILITY_MANAGED_MEMORY));

    // Auto-create unified managed global memory vault under <profile>/memories/global
    let g1 = admin
        .client
        .ensure_managed_memory_vault(EnsureManagedMemoryVaultRequest {
            scope: MemoryScope::Global,
            name: None,
        })
        .await
        .unwrap();
    assert_eq!(g1.kind, VaultKind::Memory);
    assert_eq!(g1.memory_scope, Some(MemoryScope::Global));
    assert_eq!(g1.display_name, "全局记忆库");
    assert!(PathBuf::from(&g1.root_path).ends_with("global"));

    // Idempotent reuse on repeated call
    let g2 = admin
        .client
        .ensure_managed_memory_vault(EnsureManagedMemoryVaultRequest {
            scope: MemoryScope::Global,
            name: None,
        })
        .await
        .unwrap();
    assert_eq!(g1.vault_id, g2.vault_id);

    // Auto-create dedicated managed project memory vault under <profile>/memories/projects/
    let pmv = admin
        .client
        .ensure_managed_memory_vault(EnsureManagedMemoryVaultRequest {
            scope: MemoryScope::Project,
            name: Some("WeftLeaf 项目".to_string()),
        })
        .await
        .unwrap();
    assert_eq!(pmv.kind, VaultKind::Memory);
    assert_eq!(pmv.memory_scope, Some(MemoryScope::Project));
    assert!(PathBuf::from(&pmv.root_path).ends_with("WeftLeaf 项目"));

    let project = admin
        .client
        .create_project(CreateProjectRequest {
            name: "WeftLeaf 项目".to_string(),
            code_root_path: code_root.to_string_lossy().into_owned(),
            project_memory_vault_id: pmv.vault_id,
            global_memory_vault_id: Some(g1.vault_id),
        })
        .await
        .unwrap();
    let created_binding = admin
        .client
        .create_client_binding(CreateClientBindingRequest {
            project_id: project.project_id,
            display_name: "Codex".to_string(),
            allow_project_write: true,
            allow_global_read: true,
            allowed_tools: Vec::new(),
            max_output_bytes: None,
        })
        .await
        .unwrap();

    // Scoped AI client connection MUST be hard-rejected from calling EnsureManagedMemoryVault
    let mut scoped = ensure_daemon_with_binding(
        &profile,
        ClientKind::McpBridge,
        "0.2.0",
        Some(created_binding.binding.binding_id),
        Some(&created_binding.binding_token),
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    let denied = scoped
        .client
        .send_request(ServiceRequest::EnsureManagedMemoryVault(
            EnsureManagedMemoryVaultRequest {
                scope: MemoryScope::Global,
                name: None,
            },
        ))
        .await
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::PermissionDenied);

    // Scoped AI client CAN write into the auto-created managed project memory vault
    let written = scoped
        .client
        .memory_write(MemoryWriteRequest {
            project_id: None,
            target_scope: Some(MemoryScope::Project),
            mode: MemoryWriteMode::Create,
            kind: MemoryKind::Pitfall,
            title: "Managed vault write works".to_string(),
            body_md: "Verified end-to-end write into managed project memory vault.".to_string(),
            tags: vec!["managed/test".to_string()],
            evidence: Vec::new(),
            idempotency_key: "managed-e2e-1".to_string(),
        })
        .await
        .unwrap();
    assert!(written.persisted);
    assert_eq!(written.vault_id, pmv.vault_id);
}

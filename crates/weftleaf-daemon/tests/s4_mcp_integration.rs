//! Cross-process Windows integration tests for S4 (Phase 2) using the official `rmcp` SDK client:
//! - Real `weftleaf-cli.exe mcp serve --binding <id>` spawned over stdio via `rmcp::transport::TokioChildProcess`
//! - Real `weftleafd.exe` single-instance daemon over Windows Named Pipe
//! - Protocol handshake, `ServerConfig.instructions` contract, exact 4-tool discovery & annotations
//! - Full L0/L1/L2 progressive disclosure, idempotent & self-correcting `memory_write`, global read-only hard rejection
//! - Cross-project / cross-binding isolation & zero Notes vault leakage
//! - Two concurrent MCP bridges sharing one daemon, live revocation on open bridge, and idle shutdown after disconnect

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use weftleaf_core::{
    ActivateRuleRequest, CreateClientBindingRequest, CreateDocumentRequest, CreateProjectRequest,
    MemoryKind, MemoryScope, OperationId, SourceRevision, VaultKind,
};
use weftleaf_protocol::{ClientKind, ProfilePaths, ensure_daemon};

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
    let exe = d.parent().unwrap().join("weftleaf-cli.exe");
    assert!(
        exe.exists(),
        "weftleaf-cli.exe must be built alongside weftleafd before running s4_mcp_integration (missing at {})",
        exe.display()
    );
    exe
}

fn spawn_test_daemon(profile_dir: &Path, idle_secs: u64) -> DaemonProcessGuard {
    let child = Command::new(daemon_exe())
        .arg("--profile-dir")
        .arg(profile_dir)
        .arg("--idle-timeout-secs")
        .arg(idle_secs.to_string())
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

fn json_args(v: Value) -> Map<String, Value> {
    v.as_object()
        .expect("tool arguments must be JSON object")
        .clone()
}

fn structured(res: &CallToolResult) -> &Value {
    res.structured_content
        .as_ref()
        .expect("tool result must include structured_content")
}

async fn spawn_mcp_sdk_client(
    profile_dir: &Path,
    binding_id: weftleaf_core::BindingId,
) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    let cli = cli_exe();
    let pdir = profile_dir.to_path_buf();
    let bid = binding_id.to_string();
    let (transport, _stderr) =
        TokioChildProcess::builder(tokio::process::Command::new(cli).configure(move |cmd| {
            cmd.arg("--profile-dir")
                .arg(&pdir)
                .arg("mcp")
                .arg("serve")
                .arg("--binding")
                .arg(&bid);
        }))
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn weftleaf-cli mcp serve");

    ().serve(transport)
        .await
        .expect("rmcp client handshake with weftleaf-cli mcp serve")
}

#[tokio::test]
async fn s4_mcp_sdk_full_lifecycle_rules_progressive_disclosure_write_and_isolation() {
    let tmp = TempDir::new().unwrap();
    let profile_dir = tmp.path().join("profile");
    let notes_dir = tmp.path().join("notes");
    let global_mem_dir = tmp.path().join("global-mem");
    let proj_a_mem_dir = tmp.path().join("proj-a-mem");
    let proj_b_mem_dir = tmp.path().join("proj-b-mem");
    let repo_a_dir = tmp.path().join("repo-a");
    let repo_b_dir = tmp.path().join("repo-b");
    for d in [
        &notes_dir,
        &global_mem_dir,
        &proj_a_mem_dir,
        &proj_b_mem_dir,
        &repo_a_dir,
        &repo_b_dir,
    ] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(
        repo_a_dir.join("AGENTS.md"),
        "# Host AGENTS\nAlways run `--locked` verification.\n",
    )
    .unwrap();
    std::fs::create_dir_all(repo_a_dir.join("crates/app/src")).unwrap();
    std::fs::write(
        repo_a_dir.join("crates/app/src/lib.rs"),
        "pub fn demo() -> usize { 42 }\n",
    )
    .unwrap();

    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let _daemon = spawn_test_daemon(&profile_dir, 120);
    let mut admin = wait_for_admin_client(&profile).await;

    // 1. Register private Notes vault (must never leak)
    let notes_vault = admin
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
            vault_id: notes_vault.vault_id,
            relative_path: "diary.md".to_string(),
            content:
                "# Secret Diary\nPersonal token-free private journal with unique word ZEPHYR99.\n"
                    .to_string(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        })
        .await
        .unwrap();

    // 2. Register Global Memory Vault & activate a Global Rule
    let global_vault = admin
        .client
        .open_vault_with_kind(
            global_mem_dir.to_string_lossy().into_owned(),
            VaultKind::Memory,
            Some(MemoryScope::Global),
        )
        .await
        .unwrap();
    let global_rule_doc = admin
        .client
        .create_document(CreateDocumentRequest {
            vault_id: global_vault.vault_id,
            relative_path: "rule-no-unwrap.md".to_string(),
            content: "---\nkind: rule\ntags:\n  - rust/error\n---\n\n# No Unwrap On IO\nReturn Result for user and IO errors.\n"
                .to_string(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        })
        .await
        .unwrap();
    let global_mem_entry = admin
        .client
        .get_memory_entry(global_vault.vault_id, global_rule_doc.source_id)
        .await
        .unwrap()
        .expect("global memory entry");
    admin
        .client
        .activate_rule(ActivateRuleRequest {
            memory_id: global_mem_entry.entry.memory_id,
            expected_revision: global_rule_doc.revision.clone(),
            scope_pattern: "*".to_string(),
            priority: 10,
            project_id: None,
        })
        .await
        .unwrap();

    // 3. Register Project A & Project B memory vaults and projects
    let proj_a_vault = admin
        .client
        .open_vault_with_kind(
            proj_a_mem_dir.to_string_lossy().into_owned(),
            VaultKind::Memory,
            Some(MemoryScope::Project),
        )
        .await
        .unwrap();
    let proj_b_vault = admin
        .client
        .open_vault_with_kind(
            proj_b_mem_dir.to_string_lossy().into_owned(),
            VaultKind::Memory,
            Some(MemoryScope::Project),
        )
        .await
        .unwrap();

    let project_a = admin
        .client
        .create_project(CreateProjectRequest {
            name: "ProjectAlpha".to_string(),
            code_root_path: repo_a_dir.to_string_lossy().into_owned(),
            project_memory_vault_id: Some(proj_a_vault.vault_id),
            global_memory_vault_id: Some(global_vault.vault_id),
            attach_unified_global: None,
        })
        .await
        .unwrap();
    let project_b = admin
        .client
        .create_project(CreateProjectRequest {
            name: "ProjectBeta".to_string(),
            code_root_path: repo_b_dir.to_string_lossy().into_owned(),
            project_memory_vault_id: Some(proj_b_vault.vault_id),
            global_memory_vault_id: None,
            attach_unified_global: None,
        })
        .await
        .unwrap();

    // Activate a Project A rule scoped to crates/**
    let proj_a_rule_doc = admin
        .client
        .create_document(CreateDocumentRequest {
            vault_id: proj_a_vault.vault_id,
            relative_path: "rule-crates-ipc.md".to_string(),
            content: "---\nkind: rule\ntags:\n  - rust/ipc\n---\n\n# All Writes Via Daemon\nNever touch SQLite directly from CLI or GUI.\n"
                .to_string(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        })
        .await
        .unwrap();
    let proj_a_rule_entry = admin
        .client
        .get_memory_entry(proj_a_vault.vault_id, proj_a_rule_doc.source_id)
        .await
        .unwrap()
        .expect("project rule entry");
    admin
        .client
        .activate_rule(ActivateRuleRequest {
            memory_id: proj_a_rule_entry.entry.memory_id,
            expected_revision: proj_a_rule_doc.revision.clone(),
            scope_pattern: "crates/**".to_string(),
            priority: 20,
            project_id: Some(project_a.project_id),
        })
        .await
        .unwrap();

    // 4. Create revocable bindings and save credentials locally (never passed via CLI flags)
    let created_a = admin
        .client
        .create_client_binding(CreateClientBindingRequest {
            project_id: project_a.project_id,
            display_name: "Codex-Alpha".to_string(),
            allow_project_write: true,
            allow_global_read: true,
            write_policy: None,
            allowed_tools: Vec::new(),
            max_output_bytes: None,
        })
        .await
        .unwrap();
    profile
        .save_binding_token(created_a.binding.binding_id, &created_a.binding_token)
        .unwrap();

    let created_b = admin
        .client
        .create_client_binding(CreateClientBindingRequest {
            project_id: project_b.project_id,
            display_name: "Codex-Beta".to_string(),
            allow_project_write: true,
            allow_global_read: false,
            write_policy: None,
            allowed_tools: Vec::new(),
            max_output_bytes: None,
        })
        .await
        .unwrap();
    profile
        .save_binding_token(created_b.binding.binding_id, &created_b.binding_token)
        .unwrap();

    // Verify `binding config` outputs clean snippets without raw secret token
    let cfg_out = Command::new(cli_exe())
        .arg("--profile-dir")
        .arg(&profile_dir)
        .args([
            "binding",
            "config",
            "--binding",
            &created_a.binding.binding_id.to_string(),
            "--format",
            "codex-toml",
            "--include-profile-dir",
        ])
        .output()
        .expect("run weftleaf-cli binding config");
    assert!(cfg_out.status.success());
    let cfg_text = String::from_utf8(cfg_out.stdout).unwrap();
    assert!(cfg_text.contains("[mcp_servers.weftleaf]"));
    assert!(cfg_text.contains(&created_a.binding.binding_id.to_string()));
    assert!(!cfg_text.contains(&created_a.binding_token));

    // 5. Connect official rmcp SDK Client A over stdio
    let client_a = spawn_mcp_sdk_client(&profile_dir, created_a.binding.binding_id).await;
    let peer = client_a.peer_info().expect("server peer info");
    assert_eq!(
        peer.server_info.as_ref().map(|i| i.name.as_str()),
        Some("weftleaf")
    );
    let instructions = peer
        .instructions
        .as_deref()
        .expect("ServerConfig.instructions must be populated");
    assert!(instructions.contains("get_project_context"));
    assert!(instructions.contains("memory_write"));
    assert!(instructions.contains("idempotency_key"));

    let tools = client_a.list_all_tools().await.expect("list_all_tools");
    let mut tool_names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    tool_names.sort_unstable();
    assert_eq!(
        tool_names,
        vec![
            "get_project_context",
            "memory_write",
            "read_source",
            "search_memory"
        ]
    );

    // 6. L0: get_project_context -> Project > Host AGENTS.md > Global rules + tag map
    let ctx_res = client_a
        .call_tool(
            CallToolRequestParams::new("get_project_context").with_arguments(json_args(json!({
                "target_paths": ["crates/app/src/lib.rs"],
                "task": "verify IPC rules"
            }))),
        )
        .await
        .expect("call get_project_context");
    assert_eq!(ctx_res.is_error, Some(false));
    let ctx_json = structured(&ctx_res);
    assert_eq!(ctx_json["mandatory_rules_complete"], true);
    assert_eq!(ctx_json["path_scope_resolved"], true);
    let rules = ctx_json["rules"].as_array().unwrap();
    assert_eq!(
        rules.len(),
        3,
        "expected project + host AGENTS + global rules"
    );
    assert_eq!(rules[0]["origin_kind"], "project_rule");
    assert_eq!(rules[1]["origin_kind"], "host_rule_file");
    assert_eq!(rules[2]["origin_kind"], "global_rule");
    let ctx_text = ctx_res.content[0].as_text().unwrap().text.as_str();
    assert!(
        !ctx_text.contains("ZEPHYR99"),
        "notes vault must never leak"
    );

    // 7. Write: memory_write create, idempotent replay, conflict, self-correction update, and global hard-reject
    let write_args = json!({
        "kind": "pitfall",
        "title": "Named Pipe Buffer Limit",
        "body_md": "When sending large frames, always keep payload below 64 KiB and verify expected_revision.",
        "tags": ["windows/named-pipe", "rust/ipc"],
        "evidence": [{
            "source_path": "crates/app/src/lib.rs",
            "line_start": 1,
            "line_end": 1,
            "verification_note": "Verified in integration test"
        }],
        "idempotency_key": "s4-pitfall-1"
    });
    let w1 = client_a
        .call_tool(
            CallToolRequestParams::new("memory_write")
                .with_arguments(json_args(write_args.clone())),
        )
        .await
        .expect("call memory_write create");
    assert_eq!(w1.is_error, Some(false));
    let w1_json = structured(&w1);
    assert_eq!(w1_json["persisted"], true);
    assert_eq!(w1_json["visibility"], "same_binding_unreviewed");
    assert_eq!(w1_json["trust_state"], "ai_unreviewed");
    let mem_id = w1_json["memory_id"].as_str().unwrap().to_string();
    let src_id = w1_json["source_id"].as_str().unwrap().to_string();
    let rev1 = w1_json["revision"].as_str().unwrap().to_string();

    // Idempotent replay with identical key & content
    let w1_replay = client_a
        .call_tool(CallToolRequestParams::new("memory_write").with_arguments(json_args(write_args)))
        .await
        .expect("call memory_write idempotent replay");
    assert_eq!(w1_replay.is_error, Some(false));
    assert_eq!(structured(&w1_replay)["memory_id"], mem_id);
    assert_eq!(structured(&w1_replay)["revision"], rev1);

    // Same idempotency_key with different content -> structured error conflict
    let w1_conflict = client_a
        .call_tool(
            CallToolRequestParams::new("memory_write").with_arguments(json_args(json!({
                "kind": "pitfall",
                "title": "Named Pipe Buffer Limit",
                "body_md": "Conflicting body under same key!",
                "tags": ["windows/named-pipe"],
                "idempotency_key": "s4-pitfall-1"
            }))),
        )
        .await
        .expect("call memory_write conflict");
    assert_eq!(w1_conflict.is_error, Some(true));
    assert_eq!(structured(&w1_conflict)["error_code"], "RevisionConflict");

    // Self-correction update on own `ai_unreviewed` entry with exact expected_revision
    let w2 = client_a
        .call_tool(
            CallToolRequestParams::new("memory_write").with_arguments(json_args(json!({
                "kind": "pitfall",
                "title": "Named Pipe Buffer Limit",
                "body_md": "Updated fix: cap MCP response at 64 KiB and preserve UNIQUE_RECALL_TOKEN_S4.",
                "tags": ["windows/named-pipe", "rust/ipc"],
                "evidence": [{
                    "source_path": "crates/app/src/lib.rs",
                    "verification_note": "Self-corrected after re-check"
                }],
                "idempotency_key": "s4-pitfall-1-v2",
                "memory_id": mem_id,
                "expected_revision": rev1
            }))),
        )
        .await
        .expect("call memory_write self-correction");
    assert_eq!(w2.is_error, Some(false));
    let rev2 = structured(&w2)["revision"].as_str().unwrap().to_string();
    assert_ne!(rev1, rev2);

    // Global memory write MUST be hard-rejected with PermissionDenied
    let global_write = client_a
        .call_tool(
            CallToolRequestParams::new("memory_write").with_arguments(json_args(json!({
                "kind": "convention",
                "title": "Illegal Global Write",
                "body_md": "Must never persist to global vault from AI.",
                "target_scope": "global",
                "idempotency_key": "s4-global-attempt"
            }))),
        )
        .await
        .expect("call memory_write global reject");
    assert_eq!(global_write.is_error, Some(true));
    assert_eq!(structured(&global_write)["error_code"], "PermissionDenied");

    // Wait briefly for high-priority index worker to finish indexing the written memory
    tokio::time::sleep(Duration::from_millis(400)).await;

    // 8. L1: search_memory by tag-only AND by symptom query
    let search_by_tag = client_a
        .call_tool(
            CallToolRequestParams::new("search_memory").with_arguments(json_args(json!({
                "tags": ["windows/named-pipe"]
            }))),
        )
        .await
        .expect("call search_memory by tag");
    assert_eq!(search_by_tag.is_error, Some(false));
    let hits = structured(&search_by_tag)["hits"].as_array().unwrap();
    assert!(
        hits.iter()
            .any(|h| h["memory_id"] == mem_id && h["trust_badge"] == "ai_unreviewed"),
        "expected newly written memory in tag search: {hits:?}"
    );

    // 9. L2: read_source with exact revision & stale revision check
    let read_ok = client_a
        .call_tool(
            CallToolRequestParams::new("read_source").with_arguments(json_args(json!({
                "source_id": src_id,
                "expected_revision": rev2
            }))),
        )
        .await
        .expect("call read_source exact");
    assert_eq!(read_ok.is_error, Some(false));
    assert_eq!(structured(&read_ok)["status"], "current");
    assert!(
        structured(&read_ok)["content"]
            .as_str()
            .unwrap()
            .contains("UNIQUE_RECALL_TOKEN_S4")
    );

    let read_stale = client_a
        .call_tool(
            CallToolRequestParams::new("read_source").with_arguments(json_args(json!({
                "source_id": src_id,
                "expected_revision": rev1
            }))),
        )
        .await
        .expect("call read_source stale");
    assert_eq!(read_stale.is_error, Some(false));
    assert_eq!(structured(&read_stale)["status"], "stale_revision");

    // 10. Cross-project / cross-binding isolation via Client B
    let client_b = spawn_mcp_sdk_client(&profile_dir, created_b.binding.binding_id).await;

    // Verify both MCP bridges + admin client share ONE single daemon instance
    let status = admin.client.get_status().await.unwrap();
    assert!(
        status.active_clients >= 3,
        "expected admin + 2 MCP bridges sharing one daemon, got {}",
        status.active_clients
    );

    // Client B sees zero of Project A's memories or Notes
    let search_b = client_b
        .call_tool(
            CallToolRequestParams::new("search_memory").with_arguments(json_args(json!({
                "query": "UNIQUE_RECALL_TOKEN_S4"
            }))),
        )
        .await
        .expect("client_b search");
    assert_eq!(search_b.is_error, Some(false));
    assert_eq!(structured(&search_b)["hits"].as_array().unwrap().len(), 0);

    // Client B attempting to read Project A's source_id OR private note's source_id MUST fail
    let cross_read = client_b
        .call_tool(
            CallToolRequestParams::new("read_source").with_arguments(json_args(json!({
                "source_id": src_id,
                "expected_revision": rev2
            }))),
        )
        .await
        .expect("client_b cross read");
    assert_eq!(cross_read.is_error, Some(true));
    assert!(matches!(
        structured(&cross_read)["error_code"].as_str(),
        Some("PermissionDenied" | "NotFound")
    ));

    let notes_read = client_b
        .call_tool(
            CallToolRequestParams::new("read_source").with_arguments(json_args(json!({
                "source_id": secret_note.source_id.to_string(),
                "expected_revision": secret_note.revision.as_str()
            }))),
        )
        .await
        .expect("client_b notes read");
    assert_eq!(notes_read.is_error, Some(true));
    assert!(matches!(
        structured(&notes_read)["error_code"].as_str(),
        Some("PermissionDenied" | "NotFound")
    ));

    // Close Client A; Client B must stay healthy
    client_a.cancel().await.unwrap();
    let ctx_b_ok = client_b
        .call_tool(
            CallToolRequestParams::new("get_project_context").with_arguments(json_args(json!({}))),
        )
        .await
        .expect("client_b still alive after client_a closed");
    assert_eq!(ctx_b_ok.is_error, Some(false));

    // 11. Live revocation on Client B while its MCP pipe is still open
    admin
        .client
        .revoke_client_binding(created_b.binding.binding_id)
        .await
        .unwrap();
    let ctx_b_revoked = client_b
        .call_tool(
            CallToolRequestParams::new("get_project_context").with_arguments(json_args(json!({}))),
        )
        .await
        .expect("client_b call after live revoke");
    assert_eq!(ctx_b_revoked.is_error, Some(true));
    assert_eq!(structured(&ctx_b_revoked)["error_code"], "PermissionDenied");

    client_b.cancel().await.unwrap();

    // 12. Verify structured audit log captured MCP calls
    let audit = admin
        .client
        .list_memory_audit_log(Some(project_a.project_id), 50)
        .await
        .unwrap();
    assert!(
        audit
            .iter()
            .any(|e| e.action == "memory_write_create" && e.outcome == "ok"),
        "audit log must record successful memory_write_create: {audit:?}"
    );
    assert!(
        audit
            .iter()
            .any(|e| e.action == "memory_write_update" && e.outcome == "ok"),
        "audit log must record successful memory_write_update: {audit:?}"
    );
    assert!(
        audit
            .iter()
            .any(|e| e.action == "get_project_context" && e.outcome == "complete"),
        "audit log must record get_project_context: {audit:?}"
    );
    assert!(
        audit
            .iter()
            .any(|e| e.action == "search_memory" && e.outcome == "ok"),
        "audit log must record search_memory: {audit:?}"
    );
    assert!(
        audit
            .iter()
            .any(|e| e.action == "read_source" && e.outcome == "ok"),
        "audit log must record read_source: {audit:?}"
    );

    // Silence unused imports if any
    let _ = (MemoryKind::Pitfall, SourceRevision::from_bytes(b"ok"));
}

#[tokio::test]
async fn s4_mcp_two_bridges_share_daemon_and_idle_shutdown_after_exit() {
    let tmp = TempDir::new().unwrap();
    let profile_dir = tmp.path().join("profile");
    let proj_mem_dir = tmp.path().join("proj-mem");
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&proj_mem_dir).unwrap();
    std::fs::create_dir_all(&repo_dir).unwrap();

    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let mut daemon = spawn_test_daemon(&profile_dir, 2);

    let (bid1, bid2, daemon_instance_id) = {
        let mut admin = wait_for_admin_client(&profile).await;
        let pmv = admin
            .client
            .open_vault_with_kind(
                proj_mem_dir.to_string_lossy().into_owned(),
                VaultKind::Memory,
                Some(MemoryScope::Project),
            )
            .await
            .unwrap();
        let proj = admin
            .client
            .create_project(CreateProjectRequest {
                name: "IdleDemo".to_string(),
                code_root_path: repo_dir.to_string_lossy().into_owned(),
                project_memory_vault_id: Some(pmv.vault_id),
                global_memory_vault_id: None,
                attach_unified_global: None,
            })
            .await
            .unwrap();
        let b1 = admin
            .client
            .create_client_binding(CreateClientBindingRequest {
                project_id: proj.project_id,
                display_name: "Bridge-1".to_string(),
                allow_project_write: false,
                allow_global_read: false,
                write_policy: None,
                allowed_tools: Vec::new(),
                max_output_bytes: None,
            })
            .await
            .unwrap();
        let b2 = admin
            .client
            .create_client_binding(CreateClientBindingRequest {
                project_id: proj.project_id,
                display_name: "Bridge-2".to_string(),
                allow_project_write: false,
                allow_global_read: false,
                write_policy: None,
                allowed_tools: Vec::new(),
                max_output_bytes: None,
            })
            .await
            .unwrap();
        profile
            .save_binding_token(b1.binding.binding_id, &b1.binding_token)
            .unwrap();
        profile
            .save_binding_token(b2.binding.binding_id, &b2.binding_token)
            .unwrap();
        let status = admin.client.get_status().await.unwrap();
        (
            b1.binding.binding_id,
            b2.binding.binding_id,
            status.daemon_instance_id,
        )
    }; // admin connection drops here (simulating GUI closed!)

    let c1 = spawn_mcp_sdk_client(&profile_dir, bid1).await;
    let c2 = spawn_mcp_sdk_client(&profile_dir, bid2).await;

    // Close bridge 1; bridge 2 must keep the same daemon alive past the 2s idle timeout
    c1.cancel().await.unwrap();
    tokio::time::sleep(Duration::from_millis(2600)).await;
    assert!(
        daemon.child.try_wait().unwrap().is_none(),
        "daemon must stay alive while bridge 2 is still connected"
    );

    let r2 = c2
        .call_tool(
            CallToolRequestParams::new("get_project_context").with_arguments(json_args(json!({}))),
        )
        .await
        .expect("bridge 2 query after bridge 1 exit and GUI closed");
    assert_eq!(r2.is_error, Some(false));

    // Confirm it's still the exact same daemon instance
    {
        let mut check = wait_for_admin_client(&profile).await;
        let status = check.client.get_status().await.unwrap();
        assert_eq!(status.daemon_instance_id, daemon_instance_id);
    }

    // Now close bridge 2 -> with 0 clients connected, daemon must exit cleanly after idle timeout
    c2.cancel().await.unwrap();

    let mut exited = false;
    for _ in 0..40 {
        if let Some(status) = daemon.child.try_wait().unwrap() {
            assert!(status.success(), "daemon should exit cleanly on idle");
            exited = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        exited,
        "weftleafd should exit cleanly after all MCP bridges disconnect and idle timeout elapses"
    );
}

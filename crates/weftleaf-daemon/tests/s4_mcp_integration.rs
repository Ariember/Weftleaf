//! Cross-process Windows integration tests for the streamlined 5-tool MCP stdio bridge
//! using the official `rmcp` SDK client:
//! - Real `weftleaf-cli.exe mcp serve --client <slug> [--project-root <dir>]` over stdio
//! - Real `weftleafd.exe` single-instance daemon over Windows Named Pipe
//! - Exact 5-tool discovery (`list_memories`, `read_memory`, `remember`, `update_memory`, `forget_memory`)
//! - Cross-client shared memory (Codex + Claude Code), bidirectional move, secret & protection guards,
//!   GlobalOnly safety when project is unresolved, and live revocation on an open MCP bridge.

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
    AiClientPreset, ConfigureMemoryStorageRequest, CreateAiClientRequest, ListMemoryEntriesRequest,
    SetMemoryProtectedRequest,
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
    client_slug: &str,
    project_root: Option<&Path>,
) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    let cli = cli_exe();
    let pdir = profile_dir.to_path_buf();
    let slug = client_slug.to_string();
    let proj = project_root.map(Path::to_path_buf);
    let (transport, _stderr) =
        TokioChildProcess::builder(tokio::process::Command::new(cli).configure(move |cmd| {
            cmd.arg("--profile-dir")
                .arg(&pdir)
                .arg("mcp")
                .arg("serve")
                .arg("--client")
                .arg(&slug);
            if let Some(ref p) = proj {
                cmd.arg("--project-root").arg(p);
            }
        }))
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn weftleaf-cli mcp serve");

    ().serve(transport)
        .await
        .expect("rmcp client handshake with weftleaf-cli mcp serve")
}

#[tokio::test]
async fn s4_mcp_five_tools_cross_client_sharing_move_protection_and_revocation() {
    let tmp = TempDir::new().unwrap();
    let profile_dir = tmp.path().join("profile");
    let code_root = tmp.path().join("code");
    let repo_a = code_root.join("project-alpha");
    let unauth_repo = tmp.path().join("unauth-repo");
    std::fs::create_dir_all(repo_a.join(".git")).unwrap();
    std::fs::create_dir_all(unauth_repo.join(".git")).unwrap();

    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let _daemon = spawn_test_daemon(&profile_dir, 120);
    let mut admin = wait_for_admin_client(&profile).await;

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
    profile
        .save_client_token(&codex.client.slug, &codex.raw_token)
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
    profile
        .save_client_token(&claude.client.slug, &claude.raw_token)
        .unwrap();

    // 1. Spawn Codex MCP bridge in repo_a & verify exact 5 tools.
    let codex_mcp = spawn_mcp_sdk_client(&profile_dir, &codex.client.slug, Some(&repo_a)).await;
    let tools = codex_mcp.list_all_tools().await.unwrap();
    let mut tool_names: Vec<String> = tools.iter().map(|t| t.name.to_string()).collect();
    tool_names.sort();
    assert_eq!(
        tool_names,
        vec![
            "forget_memory",
            "list_memories",
            "read_memory",
            "remember",
            "update_memory"
        ]
    );

    // 2. Codex saves a project memory + a global preference autonomously.
    let rem_proj = codex_mcp
        .call_tool(
            CallToolRequestParams::new("remember").with_arguments(json_args(json!({
                "title": "IPC 重连策略",
                "description": "管道断开时先重连再重放项目上下文",
                "body": "Named Pipe 断开后需重新发送 ResolveSessionProject。"
            }))),
        )
        .await
        .unwrap();
    assert_ne!(rem_proj.is_error, Some(true));
    let proj_id = structured(&rem_proj)["id"].as_str().unwrap().to_string();
    assert_eq!(structured(&rem_proj)["layer"], "project");

    let rem_glob = codex_mcp
        .call_tool(
            CallToolRequestParams::new("remember").with_arguments(json_args(json!({
                "title": "回答简洁风格",
                "description": "所有仓库回复保持简洁直奔重点",
                "body": "先给结论和关键路径，避免冗长铺垫。",
                "layer": "global"
            }))),
        )
        .await
        .unwrap();
    assert_ne!(rem_glob.is_error, Some(true));
    let glob_id = structured(&rem_glob)["id"].as_str().unwrap().to_string();
    assert_eq!(structured(&rem_glob)["layer"], "global");

    // 3. Secret blocked at MCP write gate.
    let secret_res = codex_mcp
        .call_tool(
            CallToolRequestParams::new("remember").with_arguments(json_args(json!({
                "title": "密钥泄露测试",
                "description": "不应保存",
                "body": "GITHUB_TOKEN=ghp_1234567890abcdefghijklmnop"
            }))),
        )
        .await
        .unwrap();
    assert_eq!(secret_res.is_error, Some(true));

    // 4. Spawn Claude Code MCP bridge in repo_a: immediately sees & updates Codex's entry!
    let claude_mcp = spawn_mcp_sdk_client(&profile_dir, &claude.client.slug, Some(&repo_a)).await;
    let list_res = claude_mcp
        .call_tool(
            CallToolRequestParams::new("list_memories").with_arguments(json_args(json!({
                "query": "Named Pipe"
            }))),
        )
        .await
        .unwrap();
    assert_ne!(list_res.is_error, Some(true));
    let items = structured(&list_res)["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], proj_id);

    let read_res = claude_mcp
        .call_tool(
            CallToolRequestParams::new("read_memory")
                .with_arguments(json_args(json!({ "id": proj_id }))),
        )
        .await
        .unwrap();
    assert_ne!(read_res.is_error, Some(true));
    let rev = structured(&read_res)["rev"].as_str().unwrap().to_string();

    let upd_res = claude_mcp
        .call_tool(
            CallToolRequestParams::new("update_memory").with_arguments(json_args(json!({
                "id": proj_id,
                "rev": rev,
                "description": "管道断开时自动重连并恢复会话项目",
                "layer": "global"
            }))),
        )
        .await
        .unwrap();
    assert_ne!(upd_res.is_error, Some(true));
    assert_eq!(structured(&upd_res)["moved"], true);
    assert_eq!(structured(&upd_res)["layer"], "global");
    let rev_after_move = structured(&upd_res)["rev"].as_str().unwrap().to_string();

    // 5. Human protects `glob_id` -> AI cannot forget it; `proj_id` (unprotected) CAN be forgotten.
    let all_entries = admin
        .client
        .list_memory_entries(ListMemoryEntriesRequest::default())
        .await
        .unwrap();
    let glob_uuid = all_entries
        .iter()
        .find(|e| e.short_id == glob_id)
        .unwrap()
        .memory_id;
    admin
        .client
        .set_memory_protected(SetMemoryProtectedRequest {
            memory_id: glob_uuid,
            protected: true,
        })
        .await
        .unwrap();

    let read_glob = claude_mcp
        .call_tool(
            CallToolRequestParams::new("read_memory")
                .with_arguments(json_args(json!({ "id": glob_id }))),
        )
        .await
        .unwrap();
    let glob_rev = structured(&read_glob)["rev"].as_str().unwrap().to_string();
    let prot_forget = claude_mcp
        .call_tool(
            CallToolRequestParams::new("forget_memory").with_arguments(json_args(json!({
                "id": glob_id,
                "rev": glob_rev
            }))),
        )
        .await
        .unwrap();
    assert_eq!(prot_forget.is_error, Some(true));

    let ok_forget = claude_mcp
        .call_tool(
            CallToolRequestParams::new("forget_memory").with_arguments(json_args(json!({
                "id": proj_id,
                "rev": rev_after_move
            }))),
        )
        .await
        .unwrap();
    assert_ne!(ok_forget.is_error, Some(true));
    assert_eq!(structured(&ok_forget)["trashed"], true);

    // 6. Unauthorized project root falls back safely to GlobalOnly (blocks project writes, allows global reads).
    let unauth_mcp =
        spawn_mcp_sdk_client(&profile_dir, &claude.client.slug, Some(&unauth_repo)).await;
    let unauth_list = unauth_mcp
        .call_tool(CallToolRequestParams::new("list_memories").with_arguments(json_args(json!({}))))
        .await
        .unwrap();
    assert_ne!(unauth_list.is_error, Some(true));
    assert!(structured(&unauth_list).get("project_name").is_none());
    assert!(
        structured(&unauth_list)["project_unresolved_reason"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    let unauth_proj_write = unauth_mcp
        .call_tool(
            CallToolRequestParams::new("remember").with_arguments(json_args(json!({
                "title": "未授权项目写入",
                "description": "应被拒绝",
                "body": "未授权目录不允许写入 project 层。",
                "layer": "project"
            }))),
        )
        .await
        .unwrap();
    assert_eq!(unauth_proj_write.is_error, Some(true));
    let _ = unauth_mcp.cancel().await;

    // 7. Live revocation blocks open Codex MCP bridge immediately.
    admin
        .client
        .revoke_ai_client(codex.client.client_id)
        .await
        .unwrap();
    let rev_call = codex_mcp
        .call_tool(CallToolRequestParams::new("list_memories").with_arguments(json_args(json!({}))))
        .await
        .unwrap();
    assert_eq!(rev_call.is_error, Some(true));

    let _ = codex_mcp.cancel().await;
    let _ = claude_mcp.cancel().await;
}

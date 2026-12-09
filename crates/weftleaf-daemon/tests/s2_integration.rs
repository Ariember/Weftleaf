#![cfg(windows)]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use weftleaf_core::{
    BufferRevision, CreateDocumentRequest, DeleteDocumentRequest, DocumentWriteOptions, ErrorCode,
    FilePreviewCategory, FilePreviewContent, GraphNodeKind, ImageDimensions, ImportFilesRequest,
    LinkKind, LinkResolutionStatus, LocalImageFormat, LocateSourceRequest, LocateSourceResponse,
    OperationId, QuickOpenRequest, RecoveryDraftRequest, RenameDocumentRequest, ResolveLinkRequest,
    SaveDocumentOutcome, SaveDocumentRequest, SaveLocalImageRequest, SearchNotesRequest,
    SourceRange, VaultGraphRequest,
};
use weftleaf_protocol::{
    CAPABILITY_ATTACHMENTS, CAPABILITY_DOCUMENT_MANAGE, CAPABILITY_FILE_PREVIEW, CAPABILITY_GRAPH,
    CAPABILITY_IMPORT, ClientKind, DAEMON_CAPABILITIES, ProfilePaths, try_connect_existing,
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

macro_rules! wait_until {
    ($timeout:expr, $body:expr) => {{
        let deadline = Instant::now() + $timeout;
        loop {
            if $body {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for S2 index condition after {:?}",
                $timeout
            );
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }};
}

#[tokio::test]
async fn s2_fts5_search_pagination_cross_vault_cursor_tags_quick_open_and_local_image() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    let vault_a_dir = tmp.path().join("vault_a");
    let vault_b_dir = tmp.path().join("vault_b");
    std::fs::create_dir_all(vault_a_dir.join("assets")).unwrap();
    std::fs::create_dir_all(&vault_b_dir).unwrap();

    std::fs::write(
        vault_a_dir.join("索引设计.md"),
        "---\ntitle: 笺织索引设计\ntags: [架构, rust]\n---\n\n# 笺织索引设计\n\n支持单字「笺」、双字「检索」、代码符号 `get_project_context`、`SourceRevision` 与 C++ 运算符。\n",
    )
    .unwrap();
    std::fs::write(
        vault_a_dir.join("源码约定.md"),
        "# 源码约定\n\n## 版本校验\n所有写盘都检查 `SourceRevision` 并记录 #rust 标签。\n",
    )
    .unwrap();
    std::fs::write(
        vault_b_dir.join("private_b.md"),
        "# Vault B 机密\n\n只存在于 Vault B 的词：SourceRevision 笺织检索。\n",
    )
    .unwrap();
    // Minimal 1x1 valid PNG header/bytes for local image boundary test.
    let tiny_png: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, b'I',
        b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];
    std::fs::write(vault_a_dir.join("assets/mark.png"), tiny_png).unwrap();

    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut conn = wait_connect(&profile, ClientKind::Desktop).await;
    assert!(conn.handshake.capabilities.contains(&"index".to_string()));
    assert!(conn.handshake.capabilities.contains(&"search".to_string()));

    let vault_a = conn
        .client
        .open_vault(vault_a_dir.to_string_lossy().into_owned())
        .await
        .unwrap();
    let vault_b = conn
        .client
        .open_vault(vault_b_dir.to_string_lossy().into_owned())
        .await
        .unwrap();

    // Wait for automatic startup scan of both vaults to converge.
    wait_until!(Duration::from_secs(5), {
        let a = conn
            .client
            .get_index_status(Some(vault_a.vault_id))
            .await
            .map(|s| s.indexed_sources == 2)
            .unwrap_or(false);
        let b = conn
            .client
            .get_index_status(Some(vault_b.vault_id))
            .await
            .map(|s| s.indexed_sources == 1)
            .unwrap_or(false);
        a && b
    });

    // 1. CJK 1-char, 2-char, code symbol, and safe operator query
    let cjk1 = conn
        .client
        .search_notes(SearchNotesRequest {
            vault_id: vault_a.vault_id,
            query: "笺".into(),
            tag_filter: None,
            limit: None,
            cursor: None,
        })
        .await
        .unwrap();
    assert_eq!(cjk1.hits.len(), 1);
    assert_eq!(cjk1.hits[0].relative_path, "索引设计.md");

    let sym = conn
        .client
        .search_notes(SearchNotesRequest {
            vault_id: vault_a.vault_id,
            query: "get_project_context C++".into(),
            tag_filter: None,
            limit: None,
            cursor: None,
        })
        .await
        .unwrap();
    assert_eq!(sym.hits.len(), 1);

    // 2. Pagination cursor bound to vault_a MUST be rejected by vault_b!
    let p1 = conn
        .client
        .search_notes(SearchNotesRequest {
            vault_id: vault_a.vault_id,
            query: "SourceRevision".into(),
            tag_filter: None,
            limit: Some(1),
            cursor: None,
        })
        .await
        .unwrap();
    assert_eq!(p1.hits.len(), 1);
    let cursor = p1.next_cursor.expect("expected pagination cursor");

    let cross_err = conn
        .client
        .search_notes(SearchNotesRequest {
            vault_id: vault_b.vault_id,
            query: "SourceRevision".into(),
            tag_filter: None,
            limit: Some(1),
            cursor: Some(cursor.clone()),
        })
        .await
        .unwrap_err();
    assert_eq!(cross_err.code, ErrorCode::PermissionDenied);

    let p2 = conn
        .client
        .search_notes(SearchNotesRequest {
            vault_id: vault_a.vault_id,
            query: "SourceRevision".into(),
            tag_filter: None,
            limit: Some(1),
            cursor: Some(cursor),
        })
        .await
        .unwrap();
    assert_eq!(p2.hits.len(), 1);
    assert_ne!(p1.hits[0].relative_path, p2.hits[0].relative_path);

    // 3. Tags & Quick Open (matches both notes and heading `版本校验`)
    let tags = conn.client.list_tags(vault_a.vault_id).await.unwrap();
    assert!(tags.iter().any(|t| t.tag == "rust" && t.note_count == 2));

    let qo = conn
        .client
        .quick_open(QuickOpenRequest {
            vault_id: vault_a.vault_id,
            query: "版本校验".into(),
            tag_filter: None,
            limit: Some(10),
        })
        .await
        .unwrap();
    assert_eq!(qo.len(), 1);
    assert_eq!(qo[0].relative_path, "源码约定.md");
    assert_eq!(qo[0].matched_line, Some(3));

    // 4. Local image read via daemon respects vault boundary and rejects remote URLs
    let img = conn
        .client
        .read_local_image(
            vault_a.vault_id,
            "索引设计.md".into(),
            "assets/mark.png".into(),
        )
        .await
        .unwrap();
    assert_eq!(img.format, LocalImageFormat::Png);
    assert_eq!(img.bytes, tiny_png);

    let remote_err = conn
        .client
        .read_local_image(
            vault_a.vault_id,
            "索引设计.md".into(),
            "https://example.com/evil.png".into(),
        )
        .await
        .unwrap_err();
    assert_eq!(remote_err.code, ErrorCode::PermissionDenied);
}

#[tokio::test]
async fn s2_watcher_converges_on_external_create_edit_rename_and_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    let vault_dir = tmp.path().join("vault");
    std::fs::create_dir_all(&vault_dir).unwrap();
    std::fs::write(vault_dir.join("seed.md"), "# 初始笔记\n\n基准内容。\n").unwrap();

    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut conn = wait_connect(&profile, ClientKind::Desktop).await;
    let vault = conn
        .client
        .open_vault(vault_dir.to_string_lossy().into_owned())
        .await
        .unwrap();

    wait_until!(Duration::from_secs(5), {
        conn.client
            .get_index_status(Some(vault.vault_id))
            .await
            .map(|s| s.indexed_sources == 1)
            .unwrap_or(false)
    });

    // 1. External create -> watcher automatically indexes without manual trigger!
    let created_path = vault_dir.join("watcher_note.md");
    std::fs::write(
        &created_path,
        "# 监视器测试\n\n独特创建词 AlphaWatcherToken。\n",
    )
    .unwrap();

    wait_until!(Duration::from_secs(5), {
        conn.client
            .search_notes(SearchNotesRequest {
                vault_id: vault.vault_id,
                query: "AlphaWatcherToken".into(),
                tag_filter: None,
                limit: None,
                cursor: None,
            })
            .await
            .map(|r| r.hits.len() == 1 && r.hits[0].relative_path == "watcher_note.md")
            .unwrap_or(false)
    });

    // 2. External edit -> old token disappears, new token appears!
    std::fs::write(
        &created_path,
        "# 监视器测试\n\n更新后词 BetaEditedToken。\n",
    )
    .unwrap();

    wait_until!(Duration::from_secs(5), {
        let new_ok = conn
            .client
            .search_notes(SearchNotesRequest {
                vault_id: vault.vault_id,
                query: "BetaEditedToken".into(),
                tag_filter: None,
                limit: None,
                cursor: None,
            })
            .await
            .map(|r| r.hits.len() == 1)
            .unwrap_or(false);
        let old_gone = conn
            .client
            .search_notes(SearchNotesRequest {
                vault_id: vault.vault_id,
                query: "AlphaWatcherToken".into(),
                tag_filter: None,
                limit: None,
                cursor: None,
            })
            .await
            .map(|r| r.hits.is_empty())
            .unwrap_or(false);
        new_ok && old_gone
    });

    // 3. External rename -> old path removed, new path indexed!
    let renamed_path = vault_dir.join("watcher_renamed.md");
    std::fs::rename(&created_path, &renamed_path).unwrap();

    wait_until!(Duration::from_secs(5), {
        conn.client
            .search_notes(SearchNotesRequest {
                vault_id: vault.vault_id,
                query: "BetaEditedToken".into(),
                tag_filter: None,
                limit: None,
                cursor: None,
            })
            .await
            .map(|r| r.hits.len() == 1 && r.hits[0].relative_path == "watcher_renamed.md")
            .unwrap_or(false)
    });

    // 4. External delete -> deleted content no longer returned!
    std::fs::remove_file(&renamed_path).unwrap();

    wait_until!(Duration::from_secs(5), {
        conn.client
            .search_notes(SearchNotesRequest {
                vault_id: vault.vault_id,
                query: "BetaEditedToken".into(),
                tag_filter: None,
                limit: None,
                cursor: None,
            })
            .await
            .map(|r| r.hits.is_empty())
            .unwrap_or(false)
    });
}

#[tokio::test]
async fn s2_wikilink_ambiguity_backlinks_and_stale_locate_over_ipc() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    let vault_dir = tmp.path().join("vault");
    std::fs::create_dir_all(vault_dir.join("notes")).unwrap();
    std::fs::create_dir_all(vault_dir.join("archive")).unwrap();

    std::fs::write(
        vault_dir.join("notes/架构.md"),
        "# 现代架构\n\n## 目标章节\n架构正文。\n",
    )
    .unwrap();
    std::fs::write(vault_dir.join("archive/架构.md"), "# 历史架构\n").unwrap();
    std::fs::write(
        vault_dir.join("首页.md"),
        "# 首页\n\n- 歧义：[[架构]]\n- 明确：[[notes/架构#目标章节]]\n- 缺失：[[不存在笔记]]\n",
    )
    .unwrap();

    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut conn = wait_connect(&profile, ClientKind::Desktop).await;
    let vault = conn
        .client
        .open_vault(vault_dir.to_string_lossy().into_owned())
        .await
        .unwrap();

    wait_until!(Duration::from_secs(5), {
        conn.client
            .get_index_status(Some(vault.vault_id))
            .await
            .map(|s| s.indexed_sources == 3)
            .unwrap_or(false)
    });

    // Ambiguous wikilink returns BOTH candidates, never picks randomly.
    let amb = conn
        .client
        .resolve_link(ResolveLinkRequest {
            vault_id: vault.vault_id,
            from_relative_path: "首页.md".into(),
            kind: LinkKind::WikiLink,
            raw_target: "架构".into(),
        })
        .await
        .unwrap();
    assert_eq!(amb.status, LinkResolutionStatus::Ambiguous);
    assert_eq!(amb.candidates.len(), 2);

    // Explicit wikilink resolves to `notes/架构.md` line 3 and generates a backlink!
    let target_doc = conn
        .client
        .open_document(vault.vault_id, "notes/架构.md".into())
        .await
        .unwrap();
    let meta = conn
        .client
        .get_note_metadata(vault.vault_id, target_doc.source_id)
        .await
        .unwrap();
    assert_eq!(meta.backlinks.len(), 1);
    assert_eq!(meta.backlinks[0].source_relative_path, "首页.md");

    // External modification shifts `## 目标章节` from line 3 to line 6 -> `locate_source` returns StaleRevision + relocated line!
    std::fs::write(
        vault_dir.join("notes/架构.md"),
        "# 现代架构\n\n新增段落一\n\n新增段落二\n## 目标章节\n更新后正文。\n",
    )
    .unwrap();
    let loc = conn
        .client
        .locate_source(LocateSourceRequest {
            vault_id: vault.vault_id,
            source_id: target_doc.source_id,
            expected_revision: target_doc.revision.clone(),
            range: SourceRange {
                start_byte: 0,
                end_byte: 10,
                start_line: 3,
                end_line: 3,
            },
            expected_heading: Some("目标章节".into()),
        })
        .await
        .unwrap();
    match loc {
        LocateSourceResponse::StaleRevision {
            deleted,
            current_revision,
            relocated_range,
            ..
        } => {
            assert!(!deleted);
            assert!(current_revision.is_some());
            assert_eq!(relocated_range.unwrap().start_line, 6);
        }
        other => panic!("expected StaleRevision, got {other:?}"),
    }
}

#[tokio::test]
async fn s2_cli_index_rebuild_and_deleted_index_db_preserve_state_sqlite() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    let vault_dir = tmp.path().join("vault");
    std::fs::create_dir_all(&vault_dir).unwrap();
    std::fs::write(
        vault_dir.join("note.md"),
        "# 状态隔离校验\n\n包含关键字 RebuildSafetyMarker。\n",
    )
    .unwrap();

    // Locate adjacent weftleaf-cli.exe built alongside test binary.
    let daemon_exe = PathBuf::from(env!("CARGO_BIN_EXE_weftleafd"));
    let cli_exe = daemon_exe.parent().unwrap().join("weftleaf-cli.exe");
    assert!(
        cli_exe.is_file(),
        "expected weftleaf-cli.exe alongside weftleafd at {}",
        cli_exe.display()
    );

    let vault_id;
    let source_id;
    {
        let _daemon = DaemonProcessGuard::spawn(&profile, 30);
        let mut conn = wait_connect(&profile, ClientKind::Desktop).await;
        let vault = conn
            .client
            .open_vault(vault_dir.to_string_lossy().into_owned())
            .await
            .unwrap();
        vault_id = vault.vault_id;

        let doc = conn
            .client
            .open_document(vault_id, "note.md".into())
            .await
            .unwrap();
        source_id = doc.source_id;

        // Create persistent recovery draft & conflict record in state.sqlite.
        conn.client
            .save_recovery_draft(RecoveryDraftRequest {
                vault_id,
                source_id,
                relative_path: doc.relative_path.clone(),
                base_revision: doc.revision.clone(),
                buffer_revision: BufferRevision::new(3),
                content: "# 持久恢复草稿\n".into(),
            })
            .await
            .unwrap();

        // Execute real `weftleaf-cli index rebuild --vault <id> --json`.
        let output = Command::new(&cli_exe)
            .args([
                "--profile-dir",
                &profile.profile_dir.to_string_lossy(),
                "index",
                "rebuild",
                "--vault",
                &vault_id.to_string(),
                "--json",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "CLI rebuild failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json["indexed_files"], 1);
    }

    // Stop daemon and physically delete `profile/index.sqlite` (+ WAL/SHM).
    let _ = std::fs::remove_file(&profile.index_db_path);
    let _ = std::fs::remove_file(format!("{}-wal", profile.index_db_path.display()));
    let _ = std::fs::remove_file(format!("{}-shm", profile.index_db_path.display()));

    // Restart daemon, rebuild via CLI, and verify BOTH search recovery AND state.sqlite preservation!
    let _daemon2 = DaemonProcessGuard::spawn(&profile, 30);
    let mut conn2 = wait_connect(&profile, ClientKind::Desktop).await;

    let rebuild_out = Command::new(&cli_exe)
        .args([
            "--profile-dir",
            &profile.profile_dir.to_string_lossy(),
            "index",
            "rebuild",
            "--vault",
            &vault_id.to_string(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(rebuild_out.status.success());

    let search_out = Command::new(&cli_exe)
        .args([
            "--profile-dir",
            &profile.profile_dir.to_string_lossy(),
            "search",
            "--vault",
            &vault_id.to_string(),
            "RebuildSafetyMarker",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(search_out.status.success());
    let search_json: serde_json::Value = serde_json::from_slice(&search_out.stdout).unwrap();
    assert_eq!(search_json["hits"].as_array().unwrap().len(), 1);
    assert_eq!(search_json["hits"][0]["source_id"], source_id.to_string());

    // Persistent recovery records in `state.sqlite` MUST still exist!
    let recoveries = conn2.client.list_recoveries(vault_id).await.unwrap();
    assert_eq!(recoveries.len(), 1);
    assert_eq!(recoveries[0].source_id, source_id);
}

#[tokio::test]
async fn s2_background_rebuild_does_not_block_interactive_open_and_save() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    let vault_dir = tmp.path().join("vault");
    std::fs::create_dir_all(&vault_dir).unwrap();

    // Generate 300 Markdown files so rebuild takes measurable time while interactive I/O runs concurrently.
    for i in 0..300 {
        std::fs::write(
            vault_dir.join(format!("doc_{i:04}.md")),
            format!(
                "# 并发性能笔记 {i}\n\n包含中文正文、代码符号 `concurrent_worker_{i}` 与链接 [[doc_0000]]。\n"
            ),
        )
        .unwrap();
    }

    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut client_a = wait_connect(&profile, ClientKind::Cli).await;
    let mut client_b = wait_connect(&profile, ClientKind::Desktop).await;

    let vault = client_a
        .client
        .open_vault(vault_dir.to_string_lossy().into_owned())
        .await
        .unwrap();

    // Run full rebuild on Client A concurrently with interactive create/open/save on Client B!
    let vid = vault.vault_id;
    let rebuild_fut = async move { client_a.client.rebuild_index(vid).await };
    let interactive_fut = async move {
        let created = client_b
            .client
            .create_document(CreateDocumentRequest {
                vault_id: vid,
                relative_path: "interactive_live.md".into(),
                content: "# 交互写入\n\n第一版。\n".into(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: false,
            })
            .await
            .unwrap();

        let saved = client_b
            .client
            .save_document(SaveDocumentRequest {
                vault_id: vid,
                source_id: created.source_id,
                expected_revision: created.revision.clone(),
                content: "# 交互写入\n\n并发保存验证词 LiveInteractiveToken。\n".into(),
                encoding: created.encoding,
                operation_id: OperationId::new(),
                options: DocumentWriteOptions::default(),
            })
            .await
            .unwrap();
        assert!(matches!(saved, SaveDocumentOutcome::Saved { .. }));

        let reopened = client_b
            .client
            .open_document(vid, "interactive_live.md".into())
            .await
            .unwrap();
        assert!(reopened.content.contains("LiveInteractiveToken"));
        (client_b, reopened.revision)
    };

    let (rebuild_res, (mut client_b, expected_rev)) = tokio::join!(rebuild_fut, interactive_fut);
    let report = rebuild_res.unwrap();
    assert!(report.indexed_files >= 300);

    // Wait briefly for post-save high-priority index update to settle and verify live token is searchable!
    wait_until!(Duration::from_secs(5), {
        client_b
            .client
            .search_notes(SearchNotesRequest {
                vault_id: vid,
                query: "LiveInteractiveToken".into(),
                tag_filter: None,
                limit: None,
                cursor: None,
            })
            .await
            .map(|r| r.hits.len() == 1 && r.hits[0].revision == expected_rev)
            .unwrap_or(false)
    });
}

#[tokio::test]
async fn s2_open_file_preview_images_common_files_and_security_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    let vault_dir = tmp.path().join("vault_preview");
    std::fs::create_dir_all(vault_dir.join("assets")).unwrap();

    let tiny_png: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, b'I',
        b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];
    std::fs::write(vault_dir.join("assets/photo.png"), tiny_png).unwrap();
    std::fs::write(
        vault_dir.join("assets/diagram.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 80"><circle cx="40" cy="40" r="20"/></svg>"#,
    )
    .unwrap();
    std::fs::write(vault_dir.join("table.csv"), "k,v\n中文,123\n").unwrap();
    std::fs::write(vault_dir.join("config.json"), r#"{"ok":true}"#).unwrap();
    std::fs::write(vault_dir.join("doc.pdf"), b"%PDF-2.0\n%\xE2\xE3\xCF\xD3\n").unwrap();
    std::fs::write(vault_dir.join("helper.ps1"), "Get-Date\n").unwrap();

    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut conn = wait_connect(&profile, ClientKind::Desktop).await;
    assert!(
        conn.handshake
            .capabilities
            .contains(&"file_preview".to_string())
    );

    let vault = conn
        .client
        .open_vault(vault_dir.to_string_lossy().into_owned())
        .await
        .unwrap();

    // 1. Strict open_document on PNG still refuses lossy UTF-8 decoding
    let err = conn
        .client
        .open_document(vault.vault_id, "assets/photo.png".into())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedEncoding);

    // 2. open_file_preview returns PNG image payload over base64-encoded IPC frame
    let img = conn
        .client
        .open_file_preview(vault.vault_id, "assets/photo.png".into())
        .await
        .unwrap();
    assert_eq!(img.category, FilePreviewCategory::Image);
    assert!(img.allow_system_open);
    match img.content {
        FilePreviewContent::Image {
            format,
            bytes,
            dimensions,
            ..
        } => {
            assert_eq!(format, LocalImageFormat::Png);
            assert_eq!(bytes, tiny_png);
            assert_eq!(
                dimensions,
                Some(ImageDimensions {
                    width: 1,
                    height: 1
                })
            );
        }
        other => panic!("expected Image content, got {other:?}"),
    }

    // 3. SVG preview provides both vector image and source
    let svg = conn
        .client
        .open_file_preview(vault.vault_id, "assets/diagram.svg".into())
        .await
        .unwrap();
    assert_eq!(svg.category, FilePreviewCategory::Svg);
    assert!(matches!(
        svg.content,
        FilePreviewContent::Image {
            format: LocalImageFormat::Svg,
            svg_source: Some(_),
            ..
        }
    ));

    // 4. CSV table & formatted JSON & PDF overview & script safety
    let csv = conn
        .client
        .open_file_preview(vault.vault_id, "table.csv".into())
        .await
        .unwrap();
    assert!(matches!(
        csv.content,
        FilePreviewContent::Text { table: Some(_), .. }
    ));

    let json = conn
        .client
        .open_file_preview(vault.vault_id, "config.json".into())
        .await
        .unwrap();
    assert!(matches!(
        json.content,
        FilePreviewContent::Text {
            formatted_text: Some(_),
            ..
        }
    ));

    let pdf = conn
        .client
        .open_file_preview(vault.vault_id, "doc.pdf".into())
        .await
        .unwrap();
    assert_eq!(pdf.category, FilePreviewCategory::Pdf);
    assert!(pdf.allow_system_open);
    assert!(matches!(
        pdf.content,
        FilePreviewContent::Unsupported {
            detail: Some(ref d),
            ..
        } if d == "PDF 2.0"
    ));

    let ps1 = conn
        .client
        .open_file_preview(vault.vault_id, "helper.ps1".into())
        .await
        .unwrap();
    assert!(!ps1.allow_system_open);

    // 5. Vault boundary / traversal refused by daemon
    let escape_err = conn
        .client
        .open_file_preview(vault.vault_id, "../outside.png".into())
        .await
        .unwrap_err();
    assert_eq!(escape_err.code, ErrorCode::InvalidPath);
}

#[tokio::test]
async fn s2_vault_graph_ipc_live_update_and_vault_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = ProfilePaths::resolve(Some(&tmp.path().join("profile"))).unwrap();
    let vault_dir = tmp.path().join("vault");
    std::fs::create_dir_all(&vault_dir).unwrap();
    std::fs::write(
        vault_dir.join("导图中心.md"),
        "# 导图中心\n\n连接 [[节点一]] 和 [[尚未创建的节点]]。\n",
    )
    .unwrap();
    std::fs::write(
        vault_dir.join("节点一.md"),
        "# 节点一\n\n回到 [[导图中心]]。\n",
    )
    .unwrap();

    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut conn = wait_connect(&profile, ClientKind::Desktop).await;
    assert!(conn.handshake.capabilities.contains(&"graph".to_string()));

    let vault = conn
        .client
        .open_vault(vault_dir.to_string_lossy().into_owned())
        .await
        .unwrap();

    wait_until!(Duration::from_secs(5), {
        conn.client
            .get_vault_graph(VaultGraphRequest {
                vault_id: vault.vault_id,
                include_unresolved: true,
                max_nodes: None,
            })
            .await
            .map(|g| g.nodes.len() == 3 && g.edges.len() == 2)
            .unwrap_or(false)
    });

    let graph = conn
        .client
        .get_vault_graph(VaultGraphRequest {
            vault_id: vault.vault_id,
            include_unresolved: true,
            max_nodes: None,
        })
        .await
        .unwrap();
    assert_eq!(graph.total_notes, 2);
    assert!(
        graph
            .nodes
            .iter()
            .any(|n| n.kind == GraphNodeKind::Unresolved && n.label == "尚未创建的节点")
    );

    // Creating the previously unresolved note promotes it from Unresolved -> Note live via daemon index!
    let _created = conn
        .client
        .create_document(CreateDocumentRequest {
            vault_id: vault.vault_id,
            relative_path: "尚未创建的节点.md".into(),
            content: "# 尚未创建的节点\n\n现在已创建！\n".into(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        })
        .await
        .unwrap();

    wait_until!(Duration::from_secs(5), {
        conn.client
            .get_vault_graph(VaultGraphRequest {
                vault_id: vault.vault_id,
                include_unresolved: true,
                max_nodes: None,
            })
            .await
            .map(|g| {
                g.total_notes == 3
                    && g.nodes.len() == 3
                    && g.nodes.iter().all(|n| n.kind == GraphNodeKind::Note)
            })
            .unwrap_or(false)
    });

    // Requesting a graph for an unauthorized/non-existent vault fails cleanly.
    let err = conn
        .client
        .get_vault_graph(VaultGraphRequest {
            vault_id: weftleaf_core::VaultId::new(),
            include_unresolved: true,
            max_nodes: None,
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);

    // Handshake must advertise every canonical daemon capability including file_preview, graph & attachments.
    assert!(conn.handshake.has_capability(CAPABILITY_FILE_PREVIEW));
    assert!(conn.handshake.has_capability(CAPABILITY_GRAPH));
    assert!(conn.handshake.has_capability(CAPABILITY_ATTACHMENTS));
    assert!(
        conn.handshake
            .missing_capabilities(DAEMON_CAPABILITIES)
            .is_empty(),
        "daemon handshake missing capabilities: {:?}",
        conn.handshake.missing_capabilities(DAEMON_CAPABILITIES)
    );
}

#[tokio::test]
async fn daemon_create_list_and_remove_vault_preserves_files_and_writes_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let profile_dir = tmp.path().join("profile");
    let parent_dir = tmp.path().join("vaults");
    std::fs::create_dir_all(&parent_dir).unwrap();

    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut conn = wait_connect(&profile, ClientKind::Desktop).await;
    assert!(
        conn.handshake
            .has_capability(weftleaf_protocol::CAPABILITY_VAULT_MANAGE)
    );

    // Create a new local vault via daemon IPC.
    let created = conn
        .client
        .create_vault(weftleaf_core::CreateVaultRequest {
            parent_dir: parent_dir.to_string_lossy().into_owned(),
            name: "嵌入式笔记".to_string(),
            kind: weftleaf_core::VaultKind::Notes,
            memory_scope: None,
        })
        .await
        .unwrap();
    assert_eq!(created.display_name, "嵌入式笔记");
    assert!(created.available);
    assert!(created.has_marker);

    let vault_root = parent_dir.join("嵌入式笔记");
    let marker = vault_root
        .join(weftleaf_core::VAULT_MARKER_DIR)
        .join(weftleaf_core::VAULT_MANIFEST_FILE);
    assert!(marker.is_file(), "expected .weftleaf/vault.json to exist");

    // Create a note inside the new vault and verify it is indexed & searchable.
    let _note = conn
        .client
        .create_document(CreateDocumentRequest {
            vault_id: created.vault_id,
            relative_path: "stm32.md".to_string(),
            content: "# STM32 笔记\n\n时钟树配置说明。\n".to_string(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        })
        .await
        .unwrap();

    wait_until!(Duration::from_secs(5), {
        conn.client
            .search_notes(SearchNotesRequest {
                vault_id: created.vault_id,
                query: "时钟树".to_string(),
                tag_filter: None,
                limit: Some(10),
                cursor: None,
            })
            .await
            .map(|res| !res.hits.is_empty())
            .unwrap_or(false)
    });

    // List vaults reports the vault with `has_marker = true`.
    let listed = conn.client.list_vaults().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].vault_id, created.vault_id);
    assert!(listed[0].has_marker);

    // Removing the vault unregisters it from daemon state without touching files on disk.
    let removed_id = conn.client.remove_vault(created.vault_id).await.unwrap();
    assert_eq!(removed_id, created.vault_id);
    assert!(conn.client.list_vaults().await.unwrap().is_empty());
    assert!(vault_root.join("stm32.md").is_file());
    assert!(marker.is_file());
}

#[tokio::test]
async fn daemon_save_local_image_creates_sibling_assets_and_serves_preview() {
    let tmp = tempfile::tempdir().unwrap();
    let profile_dir = tmp.path().join("profile");
    let vault_dir = tmp.path().join("vault");
    let nested_dir = vault_dir.join("notes").join("sub");
    std::fs::create_dir_all(&nested_dir).unwrap();
    std::fs::write(nested_dir.join("guide.md"), "# 指南\n").unwrap();

    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut conn = wait_connect(&profile, ClientKind::Desktop).await;
    assert!(conn.handshake.has_capability(CAPABILITY_ATTACHMENTS));

    let vault = conn
        .client
        .open_vault(vault_dir.to_string_lossy().into_owned())
        .await
        .unwrap();

    let png_bytes: Vec<u8> = vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE,
    ];

    let saved = conn
        .client
        .save_local_image(SaveLocalImageRequest {
            vault_id: vault.vault_id,
            from_relative_path: "notes/sub/guide.md".to_string(),
            suggested_name: Some("screenshot.png".to_string()),
            format_hint: Some(LocalImageFormat::Png),
            bytes: png_bytes.clone(),
        })
        .await
        .unwrap();
    assert_eq!(saved.markdown_relative_path, "assets/screenshot.png");
    assert_eq!(saved.vault_relative_path, "notes/sub/assets/screenshot.png");
    assert!(nested_dir.join("assets").join("screenshot.png").is_file());

    let loaded = conn
        .client
        .read_local_image(
            vault.vault_id,
            "notes/sub/guide.md".to_string(),
            saved.markdown_relative_path.clone(),
        )
        .await
        .unwrap();
    assert_eq!(loaded.relative_path, "notes/sub/assets/screenshot.png");
    assert_eq!(loaded.bytes, png_bytes);
}

#[tokio::test]
async fn daemon_import_files_copies_into_target_folder_and_indexes_markdown() {
    let tmp = tempfile::tempdir().unwrap();
    let profile_dir = tmp.path().join("profile");
    let vault_dir = tmp.path().join("vault");
    let external_dir = tmp.path().join("external");
    std::fs::create_dir_all(vault_dir.join("notes")).unwrap();
    std::fs::create_dir_all(external_dir.join("拖拽目录")).unwrap();

    let ext_md = external_dir.join("拖拽导入测试.md");
    let ext_nested = external_dir.join("拖拽目录").join("附件说明.txt");
    std::fs::write(&ext_md, "# 拖拽导入测试\n\n青岚松烟索引验证词。\n").unwrap();
    std::fs::write(&ext_nested, "plain attachment").unwrap();

    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut conn = wait_connect(&profile, ClientKind::Desktop).await;
    assert!(conn.handshake.has_capability(CAPABILITY_IMPORT));

    let vault = conn
        .client
        .open_vault(vault_dir.to_string_lossy().into_owned())
        .await
        .unwrap();

    let imported = conn
        .client
        .import_files(ImportFilesRequest {
            vault_id: vault.vault_id,
            target_relative_dir: "notes".to_string(),
            source_paths: vec![
                ext_md.to_string_lossy().into_owned(),
                external_dir.join("拖拽目录").to_string_lossy().into_owned(),
            ],
        })
        .await
        .unwrap();

    assert_eq!(imported.target_relative_dir, "notes");
    assert_eq!(imported.imported.len(), 2);
    assert!(vault_dir.join("notes").join("拖拽导入测试.md").is_file());
    assert!(
        vault_dir
            .join("notes")
            .join("拖拽目录")
            .join("附件说明.txt")
            .is_file()
    );

    // Imported Markdown file is queued for immediate high-priority indexing.
    wait_until!(Duration::from_secs(5), {
        conn.client
            .search_notes(SearchNotesRequest {
                vault_id: vault.vault_id,
                query: "青岚松烟".to_string(),
                tag_filter: None,
                limit: Some(10),
                cursor: None,
            })
            .await
            .map(|res| {
                res.hits
                    .iter()
                    .any(|hit| hit.relative_path == "notes/拖拽导入测试.md")
            })
            .unwrap_or(false)
    });
}

#[tokio::test]
async fn daemon_rename_and_delete_document_sync_heading_and_converge_index() {
    let tmp = tempfile::tempdir().unwrap();
    let profile_dir = tmp.path().join("profile");
    let vault_dir = tmp.path().join("vault");
    std::fs::create_dir_all(&vault_dir).unwrap();

    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut conn = wait_connect(&profile, ClientKind::Desktop).await;
    assert!(conn.handshake.has_capability(CAPABILITY_DOCUMENT_MANAGE));

    let vault = conn
        .client
        .open_vault(vault_dir.to_string_lossy().into_owned())
        .await
        .unwrap();

    let created = conn
        .client
        .create_document(CreateDocumentRequest {
            vault_id: vault.vault_id,
            relative_path: "实验报告 副本.md".to_string(),
            content: "# 实验报告 副本\n\n滤波器测量唯一检索词。\n".to_string(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        })
        .await
        .unwrap();

    // Rename via daemon IPC updates both filename and primary H1 heading.
    let renamed = conn
        .client
        .rename_document(RenameDocumentRequest {
            vault_id: vault.vault_id,
            relative_path: created.relative_path.clone(),
            new_name: "滤波器实验定稿".to_string(),
            sync_primary_heading: true,
            expected_revision: Some(created.revision.clone()),
            operation_id: OperationId::new(),
        })
        .await
        .unwrap();
    assert_eq!(renamed.source_id, Some(created.source_id));
    assert_eq!(renamed.new_relative_path, "滤波器实验定稿.md");
    assert!(renamed.heading_updated);
    assert_eq!(
        renamed.updated_content.as_deref(),
        Some("# 滤波器实验定稿\n\n滤波器测量唯一检索词。\n")
    );
    assert!(!vault_dir.join("实验报告 副本.md").exists());
    assert!(vault_dir.join("滤波器实验定稿.md").is_file());

    // Derived index converges to the renamed path and removes the old path.
    wait_until!(Duration::from_secs(5), {
        conn.client
            .search_notes(SearchNotesRequest {
                vault_id: vault.vault_id,
                query: "滤波器测量唯一检索词".to_string(),
                tag_filter: None,
                limit: Some(10),
                cursor: None,
            })
            .await
            .map(|res| res.hits.len() == 1 && res.hits[0].relative_path == "滤波器实验定稿.md")
            .unwrap_or(false)
    });

    // Delete via daemon IPC removes file and purges derived search index.
    let deleted = conn
        .client
        .delete_document(DeleteDocumentRequest {
            vault_id: vault.vault_id,
            relative_path: "滤波器实验定稿.md".to_string(),
            move_to_trash: false,
            operation_id: OperationId::new(),
        })
        .await
        .unwrap();
    assert_eq!(deleted.source_id, Some(created.source_id));
    assert!(!vault_dir.join("滤波器实验定稿.md").exists());

    wait_until!(Duration::from_secs(5), {
        conn.client
            .search_notes(SearchNotesRequest {
                vault_id: vault.vault_id,
                query: "滤波器测量唯一检索词".to_string(),
                tag_filter: None,
                limit: Some(10),
                cursor: None,
            })
            .await
            .map(|res| res.hits.is_empty())
            .unwrap_or(false)
    });
}

#[tokio::test]
async fn move_merge_and_version_history_flow_through_daemon_ipc_and_converge_index() {
    let dir = tempfile::tempdir().unwrap();
    let profile_dir = dir.path().join("profile");
    let vault_dir = dir.path().join("vault");
    std::fs::create_dir_all(&vault_dir).unwrap();

    let profile = ProfilePaths::resolve(Some(&profile_dir)).unwrap();
    let _daemon = DaemonProcessGuard::spawn(&profile, 30);
    let mut conn = wait_connect(&profile, ClientKind::Desktop).await;
    let vault = conn
        .client
        .open_vault(vault_dir.to_string_lossy().into_owned())
        .await
        .unwrap();

    let src = conn
        .client
        .create_document(weftleaf_core::CreateDocumentRequest {
            vault_id: vault.vault_id,
            relative_path: "草稿.md".to_string(),
            content: "# 草稿\n\n源笔记独特关键词。\n".to_string(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        })
        .await
        .unwrap();
    let dst = conn
        .client
        .create_document(weftleaf_core::CreateDocumentRequest {
            vault_id: vault.vault_id,
            relative_path: "总览.md".to_string(),
            content: "# 总览\n\n目标初版内容。\n".to_string(),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        })
        .await
        .unwrap();

    // Move `草稿.md` into a newly created folder via daemon IPC.
    let moved = conn
        .client
        .move_document(weftleaf_core::MoveDocumentRequest {
            vault_id: vault.vault_id,
            relative_path: "草稿.md".to_string(),
            target_dir: "归档/2026".to_string(),
            expected_revision: Some(src.revision.clone()),
            create_missing_dirs: true,
            operation_id: OperationId::new(),
        })
        .await
        .unwrap();
    assert_eq!(moved.new_relative_path, "归档/2026/草稿.md");
    assert!(moved.created_dir);

    let dirs = conn
        .client
        .list_vault_directories(vault.vault_id)
        .await
        .unwrap();
    assert!(dirs.contains(&"".to_string()));
    assert!(dirs.contains(&"归档".to_string()));
    assert!(dirs.contains(&"归档/2026".to_string()));

    // Merge moved note into `总览.md` (keeping source in test to avoid polluting OS Recycle Bin).
    let merged = conn
        .client
        .merge_documents(weftleaf_core::MergeDocumentsRequest {
            vault_id: vault.vault_id,
            source_relative_path: "归档/2026/草稿.md".to_string(),
            target_relative_path: "总览.md".to_string(),
            expected_source_revision: moved.new_revision.clone(),
            expected_target_revision: Some(dst.revision.clone()),
            delete_source: false,
            operation_id: OperationId::new(),
        })
        .await
        .unwrap();
    assert!(merged.target_updated_content.contains("目标初版内容"));
    assert!(merged.target_updated_content.contains("源笔记独特关键词"));

    // Version history of `总览.md` contains the `before_merge` snapshot and can restore cleanly.
    let history = conn
        .client
        .list_document_history(vault.vault_id, "总览.md".to_string())
        .await
        .unwrap();
    assert_eq!(history.snapshots.len(), 1);
    assert_eq!(history.snapshots[0].reason, "before_merge");
    let snap_id = history.snapshots[0].snapshot_id;

    let snap_detail = conn
        .client
        .read_document_snapshot(vault.vault_id, snap_id)
        .await
        .unwrap();
    assert_eq!(snap_detail.content, "# 总览\n\n目标初版内容。\n");

    let restored = conn
        .client
        .restore_document_snapshot(weftleaf_core::RestoreDocumentSnapshotRequest {
            vault_id: vault.vault_id,
            relative_path: "总览.md".to_string(),
            snapshot_id: snap_id,
            expected_revision: Some(merged.target_new_revision.clone()),
            operation_id: OperationId::new(),
        })
        .await
        .unwrap();
    assert_eq!(restored.restored_content, "# 总览\n\n目标初版内容。\n");
    assert!(restored.backup_snapshot_id.is_some());

    // Manual snapshot creation also succeeds via daemon IPC.
    let manual = conn
        .client
        .create_document_snapshot(weftleaf_core::CreateDocumentSnapshotRequest {
            vault_id: vault.vault_id,
            relative_path: "总览.md".to_string(),
            reason: Some("manual".to_string()),
        })
        .await
        .unwrap();
    assert_eq!(manual.reason, "manual");

    let history_after = conn
        .client
        .list_document_history(vault.vault_id, "总览.md".to_string())
        .await
        .unwrap();
    assert_eq!(history_after.snapshots.len(), 3);
}

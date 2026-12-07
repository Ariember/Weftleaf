use std::path::Path;
use std::sync::Arc;

use tempfile::TempDir;
use uuid::Uuid;
use weftleaf_mobile_core::{
    CreateDocumentInput, DeleteDocumentInput, DocumentReadModeDto, EntryKindDto, EntrySortOrder,
    ExternalStateResult, IndexStateDto, LineEndingDto, ListEntriesRequest, LocateOutcome,
    LocateSourceInput, MobileCancelToken, MobileEngine, MobileEngineConfig, MobileError,
    QuickNoteInput, QuickOpenInput, RecoveryDraftInput, RenameDocumentInput, SaveDocumentInput,
    SaveDocumentResult, SearchVaultRequest, SyncBadgeDto,
};

struct TestSandbox {
    _root: TempDir,
    files_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
}

impl TestSandbox {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let files_dir = root.path().join("files");
        let cache_dir = root.path().join("cache");
        Self {
            _root: root,
            files_dir,
            cache_dir,
        }
    }

    fn config(&self) -> MobileEngineConfig {
        MobileEngineConfig {
            persistent_files_dir: self.files_dir.to_string_lossy().into_owned(),
            evictable_cache_dir: self.cache_dir.to_string_lossy().into_owned(),
            tokio_worker_threads: 2,
            tokio_max_blocking_threads: 4,
            event_throttle_ms: 150,
        }
    }

    fn open_engine(&self) -> Arc<MobileEngine> {
        MobileEngine::open(self.config()).expect("open mobile engine")
    }
}

#[test]
fn sandbox_enforces_strict_zone_separation_and_shutdown_guard() {
    let sb = TestSandbox::new();

    // Overlapping or identical persistent/cache roots must be rejected.
    let same_err = MobileEngine::open(MobileEngineConfig {
        persistent_files_dir: sb.files_dir.to_string_lossy().into_owned(),
        evictable_cache_dir: sb.files_dir.to_string_lossy().into_owned(),
        tokio_worker_threads: 2,
        tokio_max_blocking_threads: 4,
        event_throttle_ms: 150,
    })
    .err()
    .expect("identical roots must fail");
    assert!(matches!(same_err, MobileError::InvalidPath { .. }));

    let nested_err = MobileEngine::open(MobileEngineConfig {
        persistent_files_dir: sb.files_dir.to_string_lossy().into_owned(),
        evictable_cache_dir: sb.files_dir.join("cache").to_string_lossy().into_owned(),
        tokio_worker_threads: 2,
        tokio_max_blocking_threads: 4,
        event_throttle_ms: 150,
    })
    .err()
    .expect("nested cache inside filesDir must fail");
    assert!(matches!(nested_err, MobileError::InvalidPath { .. }));

    let engine = sb.open_engine();
    let info = engine.engine_info().expect("engine info");
    assert_eq!(
        info.state_db_schema_version,
        weftleaf_storage::STATE_SCHEMA_VERSION
    );
    assert!(info.index_db_schema_version >= 1);
    assert!(!info.sync_available);
    assert!(Path::new(&info.state_db_path).exists());
    assert!(Path::new(&info.index_db_path).exists());

    engine.shutdown();
    let after_shutdown = engine.list_vaults().unwrap_err();
    assert!(matches!(after_shutdown, MobileError::Busy { .. }));
}

#[test]
fn local_read_write_preserves_bom_crlf_optimistic_lock_recovery_and_rename_delete() {
    let sb = TestSandbox::new();
    let engine = sb.open_engine();

    let vault = engine
        .create_local_vault("个人笔记".to_string())
        .expect("create vault");
    assert!(vault.has_marker);
    assert_eq!(engine.list_vaults().expect("list vaults").len(), 1);

    // Seed a UTF-8 BOM + CRLF file directly on disk to verify lossless editing fidelity.
    let raw_bom_crlf =
        b"\xEF\xBB\xBF# \xE7\xAC\xBA\xE7\xBB\x87\r\n\xE7\xAC\xAC\xE4\xB8\x80\xE8\xA1\x8C\r\n";
    let note_disk_path = Path::new(&vault.root_path).join("bom-crlf.md");
    std::fs::write(&note_disk_path, raw_bom_crlf).expect("write bom crlf");

    let opened = engine
        .open_document(vault.vault_id.clone(), "bom-crlf.md".to_string())
        .expect("open bom crlf");
    assert!(opened.encoding.has_utf8_bom);
    assert_eq!(opened.encoding.line_ending, LineEndingDto::Crlf);
    assert!(opened.encoding.trailing_newline);
    assert_eq!(opened.read_mode, DocumentReadModeDto::Editable);
    assert_eq!(opened.sync_badge, SyncBadgeDto::SavedLocal);
    assert!(!opened.has_conflict);
    assert_eq!(opened.text, "# 笺织\n第一行\n");

    // Read by stable source_id must match.
    let by_id = engine
        .read_document(vault.vault_id.clone(), opened.source_id.clone())
        .expect("read by source_id");
    assert_eq!(by_id.revision, opened.revision);
    assert_eq!(by_id.relative_path, "bom-crlf.md");

    // Save with matching revision & idempotent operation_id.
    let save_op = Uuid::new_v4().to_string();
    let save_req = SaveDocumentInput {
        vault_id: vault.vault_id.clone(),
        source_id: opened.source_id.clone(),
        expected_revision: opened.revision.clone(),
        new_text: "# 笺织\n第一行\n新增中文段落\n".to_string(),
        encoding: opened.encoding,
        operation_id: Some(save_op.clone()),
        line_ending_override: None,
        sync_filename_with_title: false,
    };
    let saved_rev = match engine.save_document(save_req.clone()).expect("save") {
        SaveDocumentResult::Saved {
            new_revision,
            index_state,
            sync_badge,
            ..
        } => {
            assert_eq!(index_state, IndexStateDto::Ready);
            assert_eq!(sync_badge, SyncBadgeDto::SavedLocal);
            new_revision
        }
        other => panic!("expected Saved, got {other:?}"),
    };

    // Exact bytes on disk must still carry UTF-8 BOM + CRLF!
    let disk_after = std::fs::read(&note_disk_path).expect("read disk after save");
    assert!(disk_after.starts_with(&[0xEF, 0xBB, 0xBF]));
    let disk_str = std::str::from_utf8(&disk_after[3..]).expect("utf8");
    assert_eq!(disk_str, "# 笺织\r\n第一行\r\n新增中文段落\r\n");

    // Idempotent retry with the same operation_id returns the exact cached revision.
    let replayed = engine.save_document(save_req).expect("idempotent retry");
    match replayed {
        SaveDocumentResult::Saved { new_revision, .. } => assert_eq!(new_revision, saved_rev),
        other => panic!("expected cached Saved, got {other:?}"),
    }

    // External modification triggers Conflict with preserved recovery copy (no silent overwrite).
    std::fs::write(
        &note_disk_path,
        b"\xEF\xBB\xBF# \xE5\xA4\x96\xE9\x83\xA8\xE6\x94\xB9\xE5\x86\x99\r\n",
    )
    .expect("external edit");
    let ext_state = engine
        .check_document_state(
            vault.vault_id.clone(),
            opened.source_id.clone(),
            saved_rev.clone(),
        )
        .expect("check state");
    assert!(matches!(
        ext_state,
        ExternalStateResult::ModifiedExternally { .. }
    ));

    let conflict = engine
        .save_document(SaveDocumentInput {
            vault_id: vault.vault_id.clone(),
            source_id: opened.source_id.clone(),
            expected_revision: saved_rev.clone(),
            new_text: "# 本机未提交修改\n".to_string(),
            encoding: opened.encoding,
            operation_id: None,
            line_ending_override: None,
            sync_filename_with_title: false,
        })
        .expect("conflict outcome");
    match conflict {
        SaveDocumentResult::Conflict { recovery_ref, .. } => {
            assert!(Path::new(&recovery_ref).exists());
        }
        other => panic!("expected Conflict, got {other:?}"),
    }

    let reopened = engine
        .open_document(vault.vault_id.clone(), "bom-crlf.md".to_string())
        .expect("reopen after conflict");
    assert!(reopened.has_conflict);
    assert_eq!(reopened.sync_badge, SyncBadgeDto::Conflict);
    assert!(reopened.pending_recovery.is_some());

    // Draft recovery for IME composing-state backgrounding + resolve_recoveries.
    let draft = engine
        .save_recovery_draft(RecoveryDraftInput {
            vault_id: vault.vault_id.clone(),
            source_id: opened.source_id.clone(),
            relative_path: "bom-crlf.md".to_string(),
            base_revision: reopened.revision.clone(),
            buffer_revision: 7,
            content: "# 草稿内容\n".to_string(),
        })
        .expect("save recovery draft");
    assert!(Path::new(&draft.recovery_path).exists());
    let recoveries = engine
        .list_recoveries(vault.vault_id.clone())
        .expect("list recoveries");
    assert!(recoveries.len() >= 2);
    let resolved_count = engine
        .resolve_recoveries(vault.vault_id.clone(), None)
        .expect("resolve all");
    assert!(resolved_count >= 2);
    assert!(
        engine
            .list_recoveries(vault.vault_id.clone())
            .expect("list empty")
            .is_empty()
    );

    // Rename preserves SourceId, syncs H1 heading, and updates FTS5 index.
    let renamed = engine
        .rename_document(RenameDocumentInput {
            vault_id: vault.vault_id.clone(),
            relative_path: "bom-crlf.md".to_string(),
            new_name: "重命名笔记".to_string(),
            sync_primary_heading: true,
            expected_revision: None,
            operation_id: None,
        })
        .expect("rename");
    assert_eq!(
        renamed.source_id.as_deref(),
        Some(opened.source_id.as_str())
    );
    assert_eq!(renamed.new_relative_path, "重命名笔记.md");
    assert!(renamed.heading_updated);

    let search_new = engine
        .search_vault(SearchVaultRequest {
            vault_id: vault.vault_id.clone(),
            query: "重命名笔记".to_string(),
            tag_filter: None,
            limit: Some(10),
            cursor: None,
        })
        .expect("search renamed");
    assert_eq!(search_new.hits.len(), 1);
    assert_eq!(search_new.hits[0].relative_path, "重命名笔记.md");

    // Delete purges FTS5 immediately.
    let deleted = engine
        .delete_document(DeleteDocumentInput {
            vault_id: vault.vault_id.clone(),
            relative_path: "重命名笔记.md".to_string(),
            move_to_trash: false,
            operation_id: None,
        })
        .expect("delete");
    assert_eq!(deleted.relative_path, "重命名笔记.md");

    let search_after_delete = engine
        .search_vault(SearchVaultRequest {
            vault_id: vault.vault_id.clone(),
            query: "重命名笔记".to_string(),
            tag_filter: None,
            limit: Some(10),
            cursor: None,
        })
        .expect("search after delete");
    assert!(search_after_delete.hits.is_empty());

    // Path traversal & internal directory protection.
    assert!(matches!(
        engine.open_document(vault.vault_id.clone(), "../escape.md".to_string()),
        Err(MobileError::InvalidPath { .. })
    ));
    assert!(matches!(
        engine.open_document(vault.vault_id, ".weftleaf/vault.json".to_string()),
        Err(MobileError::PermissionDenied { .. })
    ));
}

#[test]
fn fts5_cjk_search_pagination_locate_cancel_and_derived_index_rebuild() {
    let sb = TestSandbox::new();
    let engine = sb.open_engine();
    let vault = engine
        .create_local_vault("知识库".to_string())
        .expect("create vault");

    let doc_a = engine
        .create_document(CreateDocumentInput {
            vault_id: vault.vault_id.clone(),
            target_path: "notes/分布式架构.md".to_string(),
            initial_text: "---\ntags: [架构, rust]\n---\n\n# 分布式共识算法\n\n使用 Raft 与 WAL 保证持久一致性，链接 [[离线索引设计]]。🚀\n\n```rust\nfn replace_existing_file_with_backup() {}\n```\n".to_string(),
            operation_id: None,
            auto_rename_on_conflict: false,
        })
        .expect("create doc_a");
    let doc_b = engine
        .create_document(CreateDocumentInput {
            vault_id: vault.vault_id.clone(),
            target_path: "notes/离线索引设计.md".to_string(),
            initial_text:
                "# 离线索引设计\n\n基于 SQLite FTS5 的无词典中文单双字分词与 Raft 日志回放。\n"
                    .to_string(),
            operation_id: None,
            auto_rename_on_conflict: false,
        })
        .expect("create doc_b");

    // Paginated directory listing with NameDesc sort.
    let page1 = engine
        .list_entries(ListEntriesRequest {
            vault_id: vault.vault_id.clone(),
            folder_path: "notes".to_string(),
            sort: Some(EntrySortOrder::NameDesc),
            cursor: None,
            limit: Some(1),
        })
        .expect("page1");
    assert_eq!(page1.total_count, 2);
    assert_eq!(page1.entries.len(), 1);
    assert_eq!(page1.entries[0].kind, EntryKindDto::MarkdownFile);
    assert!(page1.entries[0].source_id.is_some());
    assert_eq!(page1.next_cursor, Some(1));

    let page2 = engine
        .list_entries(ListEntriesRequest {
            vault_id: vault.vault_id.clone(),
            folder_path: "notes".to_string(),
            sort: Some(EntrySortOrder::NameDesc),
            cursor: page1.next_cursor,
            limit: Some(1),
        })
        .expect("page2");
    assert_eq!(page2.entries.len(), 1);
    assert_ne!(page1.entries[0].name, page2.entries[0].name);
    assert_eq!(page2.next_cursor, None);

    // Dictionary-free CJK single-char & multi-char search + code symbol search.
    let cjk_single = engine
        .search_vault(SearchVaultRequest {
            vault_id: vault.vault_id.clone(),
            query: "词".to_string(),
            tag_filter: None,
            limit: Some(10),
            cursor: None,
        })
        .expect("cjk single char search");
    assert_eq!(cjk_single.hits.len(), 1);
    assert_eq!(cjk_single.hits[0].source_id, doc_b.source_id);

    let code_hits = engine
        .search_vault(SearchVaultRequest {
            vault_id: vault.vault_id.clone(),
            query: "replace_existing_file_with_backup".to_string(),
            tag_filter: Some("rust".to_string()),
            limit: Some(10),
            cursor: None,
        })
        .expect("code search");
    assert_eq!(code_hits.hits.len(), 1);
    assert_eq!(code_hits.hits[0].source_id, doc_a.source_id);
    for span in &code_hits.hits[0].highlight_ranges {
        let start = span.start_byte as usize;
        let end = span.end_byte as usize;
        assert!(end <= code_hits.hits[0].snippet.len());
        assert!(code_hits.hits[0].snippet.is_char_boundary(start));
        assert!(code_hits.hits[0].snippet.is_char_boundary(end));
    }

    // Search cursor pagination over 2 notes matching "Raft".
    let s1 = engine
        .search_vault(SearchVaultRequest {
            vault_id: vault.vault_id.clone(),
            query: "Raft".to_string(),
            tag_filter: None,
            limit: Some(1),
            cursor: None,
        })
        .expect("search page 1");
    assert_eq!(s1.hits.len(), 1);
    assert!(s1.next_cursor.is_some());
    let s2 = engine
        .search_vault(SearchVaultRequest {
            vault_id: vault.vault_id.clone(),
            query: "Raft".to_string(),
            tag_filter: None,
            limit: Some(1),
            cursor: s1.next_cursor.clone(),
        })
        .expect("search page 2");
    assert_eq!(s2.hits.len(), 1);
    assert_ne!(s1.hits[0].source_id, s2.hits[0].source_id);

    // Quick open, tags, backlinks, and stale-safe locate_source.
    let quick = engine
        .quick_open(QuickOpenInput {
            vault_id: vault.vault_id.clone(),
            query: "共识".to_string(),
            tag_filter: None,
            limit: Some(5),
        })
        .expect("quick open");
    assert_eq!(quick.len(), 1);
    assert_eq!(quick[0].source_id, doc_a.source_id);

    let tags = engine.list_tags(vault.vault_id.clone()).expect("list tags");
    assert!(tags.iter().any(|t| t.tag == "rust" && t.note_count == 1));

    let meta_b = engine
        .get_note_metadata(vault.vault_id.clone(), doc_b.source_id.clone())
        .expect("note metadata");
    assert_eq!(meta_b.backlinks.len(), 1);
    assert_eq!(meta_b.backlinks[0].source_id, doc_a.source_id);

    let hit_a = &code_hits.hits[0];
    let located = engine
        .locate_source(LocateSourceInput {
            vault_id: vault.vault_id.clone(),
            source_id: doc_a.source_id.clone(),
            expected_revision: doc_a.revision.clone(),
            range: hit_a.range,
            expected_heading: Some("分布式共识算法".to_string()),
        })
        .expect("locate current");
    assert!(matches!(located, LocateOutcome::Current { .. }));

    // Edit doc_a -> previous revision becomes StaleRevision.
    let _ = engine
        .save_document(SaveDocumentInput {
            vault_id: vault.vault_id.clone(),
            source_id: doc_a.source_id.clone(),
            expected_revision: doc_a.revision.clone(),
            new_text: "# 分布式共识算法\n\n更新后的正文内容。\n".to_string(),
            encoding: doc_a.encoding,
            operation_id: None,
            line_ending_override: None,
            sync_filename_with_title: false,
        })
        .expect("update doc_a");
    let stale = engine
        .locate_source(LocateSourceInput {
            vault_id: vault.vault_id.clone(),
            source_id: doc_a.source_id.clone(),
            expected_revision: doc_a.revision.clone(),
            range: hit_a.range,
            expected_heading: Some("分布式共识算法".to_string()),
        })
        .expect("locate stale");
    assert!(matches!(
        stale,
        LocateOutcome::StaleRevision { deleted: false, .. }
    ));

    // Cancelled rebuild respects MobileCancelToken.
    let cancel = MobileCancelToken::new();
    cancel.cancel();
    assert!(cancel.is_cancelled());
    let cancelled = engine.rebuild_vault_index(vault.vault_id.clone(), Some(cancel));
    assert!(matches!(cancelled, Err(MobileError::Cancelled { .. })));

    // ADR-004: Deleting cacheDir/index/index.sqlite and reopening engine rebuilds cleanly without
    // losing persistent state.sqlite or SourceIds!
    drop(engine);
    let _ = std::fs::remove_dir_all(sb.cache_dir.join("index"));

    let engine2 = sb.open_engine();
    let report = engine2
        .rebuild_vault_index(vault.vault_id.clone(), None)
        .expect("rebuild after cache wipe");
    assert_eq!(report.indexed_files, 2);

    let after_rebuild = engine2
        .search_vault(SearchVaultRequest {
            vault_id: vault.vault_id.clone(),
            query: "无词典中文".to_string(),
            tag_filter: None,
            limit: Some(10),
            cursor: None,
        })
        .expect("search after rebuild");
    assert_eq!(after_rebuild.hits.len(), 1);
    assert_eq!(after_rebuild.hits[0].source_id, doc_b.source_id);
}

#[test]
fn offline_quick_note_capture_attachments_idempotency_and_storage_eviction() {
    let sb = TestSandbox::new();
    let engine = sb.open_engine();
    let vault = engine
        .create_local_vault("随手记".to_string())
        .expect("create vault");

    // Stage temporary shared files outside vault (simulating Android Share Intent temp files).
    let share_tmp = tempfile::tempdir().expect("share tmp");
    let img_bytes = b"\x89PNG\r\n\x1a\nFAKE_PNG_BYTES_FOR_EXACT_COPY_TEST";
    let img_path = share_tmp.path().join("微信截图 2026.png");
    std::fs::write(&img_path, img_bytes).expect("write temp img");

    let pdf_bytes = b"%PDF-1.7\nhello attachment bytes";
    let pdf_path = share_tmp.path().join("参考资料.pdf");
    std::fs::write(&pdf_path, pdf_bytes).expect("write temp pdf");

    let op_id = Uuid::new_v4().to_string();
    let input = QuickNoteInput {
        vault_id: vault.vault_id.clone(),
        inbox_folder: "闪念收件箱".to_string(),
        title: Some("离线地铁灵感".to_string()),
        text: "在无网状态下直接落盘 Markdown 与原图，重开立即能搜到。".to_string(),
        source_url: Some("https://weftleaf.dev/docs/mobile".to_string()),
        tags: vec![
            "#闪念".to_string(),
            "离线捕获".to_string(),
            "闪念".to_string(),
        ],
        attachment_temp_paths: vec![
            img_path.to_string_lossy().into_owned(),
            pdf_path.to_string_lossy().into_owned(),
        ],
        operation_id: Some(op_id.clone()),
    };

    let first = engine
        .capture_quick_note(input.clone())
        .expect("capture quick note");
    assert!(!first.replayed);
    assert_eq!(first.index_state, IndexStateDto::Ready);
    assert_eq!(first.sync_badge, SyncBadgeDto::SavedLocal);
    assert!(first.document.relative_path.starts_with("闪念收件箱/"));
    assert_eq!(first.imported_attachments.len(), 2);
    assert!(first.imported_attachments[0].is_image);
    assert!(!first.imported_attachments[1].is_image);
    assert_eq!(
        first.imported_attachments[0].byte_len,
        img_bytes.len() as u64
    );
    assert_eq!(
        first.imported_attachments[1].byte_len,
        pdf_bytes.len() as u64
    );

    // Copied attachment bytes must match byte-for-byte with zero re-compression or mutation.
    let copied_img_abs =
        Path::new(&vault.root_path).join(&first.imported_attachments[0].vault_relative_path);
    assert_eq!(
        std::fs::read(&copied_img_abs).expect("read copied img"),
        img_bytes
    );
    let copied_pdf_abs =
        Path::new(&vault.root_path).join(&first.imported_attachments[1].vault_relative_path);
    assert_eq!(
        std::fs::read(&copied_pdf_abs).expect("read copied pdf"),
        pdf_bytes
    );

    // Immediately searchable via FTS5 offline (text + normalized tag filter).
    let hits = engine
        .search_vault(SearchVaultRequest {
            vault_id: vault.vault_id.clone(),
            query: "无网状态".to_string(),
            tag_filter: Some("闪念".to_string()),
            limit: Some(10),
            cursor: None,
        })
        .expect("search quick note");
    assert_eq!(hits.hits.len(), 1);
    assert_eq!(hits.hits[0].source_id, first.document.source_id);

    // Idempotent retry with the same operation_id must NOT duplicate the note or attachments!
    let replay = engine
        .capture_quick_note(input)
        .expect("idempotent quick note replay");
    assert!(replay.replayed);
    assert_eq!(replay.document.source_id, first.document.source_id);
    assert_eq!(replay.document.relative_path, first.document.relative_path);
    assert_eq!(replay.imported_attachments.len(), 2);

    let inbox_entries = engine
        .list_entries(ListEntriesRequest {
            vault_id: vault.vault_id.clone(),
            folder_path: "闪念收件箱".to_string(),
            sort: None,
            cursor: None,
            limit: Some(50),
        })
        .expect("list inbox");
    let md_count = inbox_entries
        .entries
        .iter()
        .filter(|e| e.kind == EntryKindDto::MarkdownFile)
        .count();
    assert_eq!(
        md_count, 1,
        "idempotent replay must leave exactly 1 quick note"
    );

    let assets_entries = engine
        .list_entries(ListEntriesRequest {
            vault_id: vault.vault_id.clone(),
            folder_path: "闪念收件箱/assets".to_string(),
            sort: None,
            cursor: None,
            limit: Some(50),
        })
        .expect("list inbox assets");
    assert_eq!(
        assets_entries.entries.len(),
        2,
        "idempotent replay must not duplicate attachments"
    );

    // Rapid second capture with a new operation_id auto-renames cleanly without overwriting.
    let second = engine
        .capture_quick_note(QuickNoteInput {
            vault_id: vault.vault_id.clone(),
            inbox_folder: "闪念收件箱".to_string(),
            title: Some("离线地铁灵感".to_string()),
            text: "第二条同标题闪念".to_string(),
            source_url: None,
            tags: vec![],
            attachment_temp_paths: vec![img_path.to_string_lossy().into_owned()],
            operation_id: None,
        })
        .expect("second capture");
    assert!(!second.replayed);
    assert_ne!(second.document.relative_path, first.document.relative_path);
    assert_ne!(
        second.imported_attachments[0].vault_relative_path,
        first.imported_attachments[0].vault_relative_path
    );

    // Invalid payloads & traversal rejected cleanly.
    assert!(matches!(
        engine.capture_quick_note(QuickNoteInput {
            vault_id: vault.vault_id.clone(),
            inbox_folder: "Inbox".to_string(),
            title: None,
            text: "   ".to_string(),
            source_url: None,
            tags: vec![],
            attachment_temp_paths: vec![],
            operation_id: None,
        }),
        Err(MobileError::InvalidPath { .. })
    ));
    assert!(matches!(
        engine.capture_quick_note(QuickNoteInput {
            vault_id: vault.vault_id.clone(),
            inbox_folder: "../outside".to_string(),
            title: None,
            text: "bad path".to_string(),
            source_url: None,
            tags: vec![],
            attachment_temp_paths: vec![],
            operation_id: None,
        }),
        Err(MobileError::InvalidPath { .. })
    ));

    // Dual-zone storage breakdown & cache eviction NEVER touch vault originals or state.sqlite.
    let blob_dir = sb.cache_dir.join("blobs").join(&vault.vault_id);
    std::fs::create_dir_all(&blob_dir).expect("create blob cache dir");
    std::fs::write(blob_dir.join("cached-remote-1.bin"), vec![7u8; 4096]).expect("write blob 1");
    std::fs::write(blob_dir.join("cached-remote-2.bin"), vec![9u8; 4096]).expect("write blob 2");

    let before = engine
        .get_storage_breakdown(Some(vault.vault_id.clone()))
        .expect("breakdown before");
    assert!(before.vault_originals_bytes > 0);
    assert!(before.index_cache_bytes > 0);
    assert_eq!(before.evictable_blob_bytes, 8192);

    let freed = engine
        .evict_cache(Some(vault.vault_id.clone()), Some(4096))
        .expect("evict 4096 bytes");
    assert_eq!(freed, 4096);

    let after = engine
        .get_storage_breakdown(Some(vault.vault_id.clone()))
        .expect("breakdown after");
    assert_eq!(after.evictable_blob_bytes, 4096);
    assert_eq!(
        after.vault_originals_bytes, before.vault_originals_bytes,
        "cache eviction must never delete vault originals"
    );
    assert!(copied_img_abs.exists());
}

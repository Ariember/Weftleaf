use std::fs;
use std::io::Write;
use std::path::Path;

use tempfile::TempDir;
use weftleaf_mobile_core::{
    CreateDocumentInput, ExportVaultZipInput, ImportConflictPolicyDto, ImportLocalFileInput,
    ImportVaultDirectoryInput, ImportVaultZipInput, LineEndingDto, ListMemoryCardsInput,
    MemoryScopeDto, MobileEngine, MobileEngineConfig, MobileError, SaveDocumentInput,
    SearchVaultRequest, TextEncodingDto, VaultKindDto,
};

fn open_test_engine() -> (TempDir, std::sync::Arc<MobileEngine>) {
    let tmp = TempDir::new().expect("tempdir");
    let files_dir = tmp.path().join("files");
    let cache_dir = tmp.path().join("cache");
    let engine = MobileEngine::open(MobileEngineConfig {
        persistent_files_dir: files_dir.to_string_lossy().into_owned(),
        evictable_cache_dir: cache_dir.to_string_lossy().into_owned(),
        tokio_worker_threads: 2,
        tokio_max_blocking_threads: 4,
        event_throttle_ms: 150,
    })
    .expect("open MobileEngine");
    (tmp, engine)
}

#[test]
fn export_and_import_zip_preserves_bom_crlf_cjk_attachments_and_fts5() {
    let (tmp, engine) = open_test_engine();
    let src_vault = engine
        .create_local_vault("原始知识库".to_string())
        .expect("create vault");

    // 1. Create a UTF-8 BOM + CRLF Chinese Markdown note.
    let created = engine
        .create_document(CreateDocumentInput {
            vault_id: src_vault.vault_id.clone(),
            target_path: "中文目录/笺织归档测试.md".to_string(),
            initial_text: "# 笺织归档测试\n\n原始正文包含无词典中文检索词：沙盒导出验证。\n"
                .to_string(),
            operation_id: None,
            auto_rename_on_conflict: false,
        })
        .expect("create md");
    engine
        .save_document(SaveDocumentInput {
            vault_id: src_vault.vault_id.clone(),
            source_id: created.source_id.clone(),
            expected_revision: created.revision.clone(),
            new_text: "# 笺织归档测试\n\n原始正文包含无词典中文检索词：沙盒导出验证。\n"
                .to_string(),
            encoding: TextEncodingDto {
                has_utf8_bom: true,
                line_ending: LineEndingDto::Crlf,
                trailing_newline: true,
            },
            line_ending_override: Some(LineEndingDto::Crlf),
            sync_filename_with_title: false,
            operation_id: None,
        })
        .expect("save bom+crlf");

    // 2. Import a binary PNG attachment.
    let src_png = tmp.path().join("sample.png");
    let png_bytes: Vec<u8> = vec![
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4, 5, 6,
    ];
    fs::write(&src_png, &png_bytes).expect("write png");
    engine
        .import_local_file(ImportLocalFileInput {
            vault_id: src_vault.vault_id.clone(),
            source_temp_path: src_png.to_string_lossy().into_owned(),
            target_relative_path: "assets/封面图.png".to_string(),
            auto_rename_on_conflict: false,
        })
        .expect("import png");

    // 3. Export vault to standard ZIP.
    let zip_path = tmp.path().join("export-vault.zip");
    let exported = engine
        .export_vault_to_zip(
            ExportVaultZipInput {
                vault_id: src_vault.vault_id.clone(),
                output_zip_path: zip_path.to_string_lossy().into_owned(),
                include_attachments: true,
                include_cached_remote_attachments: true,
            },
            None,
        )
        .expect("export zip");
    assert_eq!(exported.exported_markdown_count, 1);
    assert_eq!(exported.exported_attachment_count, 1);
    assert_eq!(exported.skipped_remote_only_count, 0);
    assert!(exported.archive_size_bytes > 0);
    assert!(zip_path.is_file());

    // 4. Import into a brand-new sandbox vault.
    let imported = engine
        .import_vault_from_zip(
            ImportVaultZipInput {
                source_zip_path: zip_path.to_string_lossy().into_owned(),
                target_vault_id: None,
                new_vault_name: Some("导入后的知识库".to_string()),
                target_subfolder: None,
                conflict_policy: Some(ImportConflictPolicyDto::AutoRename),
                strip_common_root_dir: true,
                import_as_memory_scope: None,
            },
            None,
        )
        .expect("import zip");
    assert!(imported.created_new_vault);
    assert_eq!(imported.vault_kind, VaultKindDto::Notes);
    assert_eq!(imported.imported_markdown_count, 1);
    assert_eq!(imported.imported_attachment_count, 1);
    assert_eq!(imported.renamed_conflict_count, 0);
    assert_eq!(imported.indexed_sources, 1);

    // Verify exact raw BOM + CRLF bytes preserved.
    let reopened = engine
        .open_document(
            imported.vault_id.clone(),
            "中文目录/笺织归档测试.md".to_string(),
        )
        .expect("reopen imported md");
    assert!(reopened.encoding.has_utf8_bom);
    assert_eq!(reopened.encoding.line_ending, LineEndingDto::Crlf);

    let vaults = engine.list_vaults().expect("list vaults");
    let imported_vault = vaults
        .iter()
        .find(|v| v.vault_id == imported.vault_id)
        .expect("imported vault present");
    let raw_src =
        fs::read(Path::new(&src_vault.root_path).join("中文目录/笺织归档测试.md")).unwrap();
    let raw_dst =
        fs::read(Path::new(&imported_vault.root_path).join("中文目录/笺织归档测试.md")).unwrap();
    assert_eq!(
        raw_src, raw_dst,
        "imported Markdown bytes must match byte-for-byte"
    );

    let imported_png =
        fs::read(Path::new(&imported_vault.root_path).join("assets/封面图.png")).unwrap();
    assert_eq!(
        imported_png, png_bytes,
        "imported binary attachment must match byte-for-byte"
    );

    // Verify immediate FTS5 Chinese search hits.
    let hits = engine
        .search_vault(SearchVaultRequest {
            vault_id: imported.vault_id.clone(),
            query: "沙盒导出验证".to_string(),
            tag_filter: None,
            limit: Some(10),
            cursor: None,
        })
        .expect("fts5 search");
    assert_eq!(hits.total_hits, 1);

    // 5. Re-import into the same vault with AutoRename & SkipExisting conflict policies.
    let renamed = engine
        .import_vault_from_zip(
            ImportVaultZipInput {
                source_zip_path: zip_path.to_string_lossy().into_owned(),
                target_vault_id: Some(imported.vault_id.clone()),
                new_vault_name: None,
                target_subfolder: None,
                conflict_policy: Some(ImportConflictPolicyDto::AutoRename),
                strip_common_root_dir: true,
                import_as_memory_scope: None,
            },
            None,
        )
        .expect("reimport autorename");
    assert!(!renamed.created_new_vault);
    assert_eq!(renamed.renamed_conflict_count, 2);

    let skipped = engine
        .import_vault_from_zip(
            ImportVaultZipInput {
                source_zip_path: zip_path.to_string_lossy().into_owned(),
                target_vault_id: Some(imported.vault_id.clone()),
                new_vault_name: None,
                target_subfolder: None,
                conflict_policy: Some(ImportConflictPolicyDto::SkipExisting),
                strip_common_root_dir: true,
                import_as_memory_scope: None,
            },
            None,
        )
        .expect("reimport skip");
    assert_eq!(skipped.skipped_existing_count, 2);
    assert_eq!(skipped.imported_markdown_count, 0);
}

#[test]
fn import_zip_rejects_zip_slip_paths() {
    let (tmp, engine) = open_test_engine();
    let bad_zip = tmp.path().join("evil-slip.zip");
    write_minimal_stored_zip(&bad_zip, &[("../escape.md", b"pwned")]);

    let err = engine
        .import_vault_from_zip(
            ImportVaultZipInput {
                source_zip_path: bad_zip.to_string_lossy().into_owned(),
                target_vault_id: None,
                new_vault_name: Some("evil".to_string()),
                target_subfolder: None,
                conflict_policy: None,
                strip_common_root_dir: false,
                import_as_memory_scope: None,
            },
            None,
        )
        .expect_err("must reject zip slip");
    assert!(
        matches!(err, MobileError::InvalidPath { .. }),
        "got {err:?}"
    );
}

#[test]
fn memory_vault_readonly_cards_and_write_guard() {
    let (tmp, engine) = open_test_engine();
    let stage_dir = tmp.path().join("desktop-memory-export");
    fs::create_dir_all(&stage_dir).unwrap();
    fs::write(
        stage_dir.join("android-ime-rule.md"),
        "---\ndescription: 组合态期间禁止改写 TextFieldValue\ntags: [android, ime]\n---\n\n# 中文 IME 组合态红线\n\n拼音组词期间禁止触发全文回写或同步落盘。\n",
    )
    .unwrap();
    fs::write(
        stage_dir.join("sync-outbox.md"),
        "# Outbox 幂等原则\n\n所有本地写入经 Rust 唯一写者入队 sync_outbox。\n",
    )
    .unwrap();

    let imported = engine
        .import_vault_from_directory(
            ImportVaultDirectoryInput {
                source_dir_path: stage_dir.to_string_lossy().into_owned(),
                target_vault_id: None,
                new_vault_name: Some("全局开发记忆".to_string()),
                target_subfolder: None,
                conflict_policy: None,
                import_as_memory_scope: Some(MemoryScopeDto::Global),
            },
            None,
        )
        .expect("import memory dir");
    assert_eq!(imported.vault_kind, VaultKindDto::Memory);
    assert_eq!(imported.imported_markdown_count, 2);

    // List read-only cards with tag filter.
    let page = engine
        .list_memory_cards(ListMemoryCardsInput {
            vault_id: imported.vault_id.clone(),
            query: None,
            tag_filter: Some("ime".to_string()),
            cursor: None,
            limit: Some(20),
        })
        .expect("list memory cards");
    assert!(page.read_only);
    assert_eq!(page.memory_scope, Some(MemoryScopeDto::Global));
    assert_eq!(page.total_count, 1);
    assert_eq!(page.cards[0].title, "中文 IME 组合态红线");
    assert_eq!(
        page.cards[0].description,
        "组合态期间禁止改写 TextFieldValue"
    );
    assert!(page.cards[0].is_protected);

    // Read single card detail.
    let detail = engine
        .read_memory_card(imported.vault_id.clone(), "android-ime-rule.md".to_string())
        .expect("read memory card");
    assert!(detail.read_only);
    assert!(
        detail
            .body_markdown
            .contains("拼音组词期间禁止触发全文回写")
    );

    // Verify mobile write operations are strictly rejected on VaultKind::Memory.
    let write_err = engine
        .create_document(CreateDocumentInput {
            vault_id: imported.vault_id.clone(),
            target_path: "should-fail.md".to_string(),
            initial_text: "nope".to_string(),
            operation_id: None,
            auto_rename_on_conflict: false,
        })
        .expect_err("memory vault must be read-only on mobile");
    assert!(
        matches!(write_err, MobileError::PermissionDenied { .. }),
        "got {write_err:?}"
    );
}

fn write_minimal_stored_zip(path: &Path, files: &[(&str, &[u8])]) {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, data) in files {
        let offset = out.len() as u32;
        let name_b = name.as_bytes();
        let mut crc = flate2::Crc::new();
        crc.update(data);
        let crc_val = crc.sum();

        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0x0800u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc_val.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(data);

        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0x0800u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc_val.to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&offset.to_le_bytes());
        cd.extend_from_slice(name_b);
    }
    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());

    let mut f = fs::File::create(path).unwrap();
    f.write_all(&out).unwrap();
}

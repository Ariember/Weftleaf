//! End-to-end integration tests for WebDAV bi-directional sync and Local/WebDAV backup +
//! retention rotation + safe restore over real `weftleafd` Named Pipe IPC and real HTTP WebDAV.

#![cfg(windows)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use weftleaf_core::{
    BackupLocation, BackupRestoreMode, BackupTargetKind, ConfigureBackupRequest,
    CreateBackupRequest, ErrorCode, ListBackupsRequest, RestoreBackupRequest, SourceRevision,
    SyncPairingRequest, VaultKind, WebDavSyncConfigureRequest, WebDavSyncUnbindRequest,
    WebDavTestConnectionRequest,
};
use weftleaf_protocol::{
    CAPABILITY_BACKUP, CAPABILITY_WEBDAV_SYNC, ClientKind, ProfilePaths, ServiceRequest,
    ServiceResponse, try_connect_existing,
};

struct DaemonGuard {
    child: Child,
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_test_daemon(profile: &ProfilePaths) -> DaemonGuard {
    let exe = env!("CARGO_BIN_EXE_weftleafd");
    let child = Command::new(exe)
        .arg("--profile-dir")
        .arg(&profile.profile_dir)
        .arg("--idle-timeout-secs")
        .arg("120")
        .arg("--no-tray")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn weftleafd");
    DaemonGuard { child }
}

async fn connect_ready(profile: &ProfilePaths) -> weftleaf_protocol::ConnectedClient {
    for _ in 0..80 {
        if let Ok(Some(conn)) =
            try_connect_existing(profile, ClientKind::Desktop, env!("CARGO_PKG_VERSION")).await
        {
            return conn;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for weftleafd named pipe");
}

#[derive(Default)]
struct MockDavState {
    files: BTreeMap<String, (Vec<u8>, String)>,
    dirs: BTreeSet<String>,
    expected_auth: Option<String>,
}

async fn spawn_mock_webdav(state: Arc<Mutex<MockDavState>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let st = Arc::clone(&state);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos;
                    }
                };
                let header_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                let mut lines = header_str.lines();
                let req_line = lines.next().unwrap_or("");
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_string();
                let raw_target = parts.next().unwrap_or("/").to_string();

                let mut content_len = 0usize;
                let mut auth_header = None;
                let mut depth_header = String::from("0");
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        } else if k.eq_ignore_ascii_case("authorization") {
                            auth_header = Some(v.trim().to_string());
                        } else if k.eq_ignore_ascii_case("depth") {
                            depth_header = v.trim().to_string();
                        }
                    }
                }

                let mut body = buf[header_end + 4..].to_vec();
                while body.len() < content_len {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    body.extend_from_slice(&tmp[..n]);
                }
                body.truncate(content_len);

                let (status_line, extra_headers, resp_body) = handle_mock_dav(
                    &st,
                    &method,
                    &raw_target,
                    auth_header.as_deref(),
                    &depth_header,
                    body,
                );

                let response = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n",
                    resp_body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.write_all(&resp_body).await;
            });
        }
    });
    format!("http://{addr}/dav")
}

fn handle_mock_dav(
    state: &Arc<Mutex<MockDavState>>,
    method: &str,
    raw_target: &str,
    auth: Option<&str>,
    depth: &str,
    body: Vec<u8>,
) -> (&'static str, String, Vec<u8>) {
    let mut st = state.lock().unwrap();
    if let Some(expected) = &st.expected_auth
        && auth != Some(expected.as_str())
    {
        return (
            "401 Unauthorized",
            "WWW-Authenticate: Basic realm=\"dav\"\r\n".to_string(),
            Vec::new(),
        );
    }

    let decoded = percent_decode(raw_target);
    let rel = decoded
        .trim_start_matches('/')
        .strip_prefix("dav")
        .unwrap_or("")
        .trim_matches('/')
        .to_string();

    match method {
        "OPTIONS" => (
            "200 OK",
            "DAV: 1, 2\r\nServer: MockDAV/1.0\r\n".to_string(),
            Vec::new(),
        ),
        "MKCOL" => {
            if !rel.is_empty() {
                st.dirs.insert(rel);
            }
            ("201 Created", String::new(), Vec::new())
        }
        "PUT" => {
            let etag = format!("etag-{}", SourceRevision::from_bytes(&body).as_str());
            if let Some((parent, _)) = rel.rsplit_once('/') {
                let mut pref = String::new();
                for seg in parent.split('/') {
                    if !pref.is_empty() {
                        pref.push('/');
                    }
                    pref.push_str(seg);
                    st.dirs.insert(pref.clone());
                }
            }
            st.files.insert(rel, (body, etag.clone()));
            ("201 Created", format!("ETag: \"{etag}\"\r\n"), Vec::new())
        }
        "GET" => match st.files.get(&rel) {
            Some((data, etag)) => ("200 OK", format!("ETag: \"{etag}\"\r\n"), data.clone()),
            None => ("404 Not Found", String::new(), Vec::new()),
        },
        "DELETE" => {
            st.files.remove(&rel);
            st.dirs.remove(&rel);
            ("204 No Content", String::new(), Vec::new())
        }
        "PROPFIND" => {
            let exists = rel.is_empty() || st.dirs.contains(&rel) || st.files.contains_key(&rel);
            if !exists {
                return ("404 Not Found", String::new(), Vec::new());
            }
            let mut xml = String::from(
                r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:">"#,
            );
            let self_href = if rel.is_empty() {
                "/dav/".to_string()
            } else {
                format!("/dav/{}/", percent_encode_path(&rel))
            };
            xml.push_str(&format!(
                "<D:response><D:href>{self_href}</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
            ));
            if depth == "1" {
                let prefix = if rel.is_empty() {
                    String::new()
                } else {
                    format!("{rel}/")
                };
                let mut direct_dirs = BTreeSet::new();
                for d in &st.dirs {
                    if let Some(rest) = d.strip_prefix(&prefix)
                        && !rest.is_empty()
                    {
                        let first = rest.split('/').next().unwrap();
                        direct_dirs.insert(format!("{prefix}{first}"));
                    }
                }
                for d in direct_dirs {
                    xml.push_str(&format!(
                        "<D:response><D:href>/dav/{}/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
                        percent_encode_path(&d)
                    ));
                }
                for (f, (data, etag)) in &st.files {
                    if let Some(rest) = f.strip_prefix(&prefix)
                        && !rest.is_empty()
                        && !rest.contains('/')
                    {
                        xml.push_str(&format!(
                            "<D:response><D:href>/dav/{}</D:href><D:propstat><D:prop><D:resourcetype/><D:getetag>\"{etag}\"</D:getetag><D:getcontentlength>{}</D:getcontentlength></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
                            percent_encode_path(f),
                            data.len()
                        ));
                    }
                }
            }
            xml.push_str("</D:multistatus>");
            (
                "207 Multi-Status",
                "Content-Type: application/xml; charset=utf-8\r\n".to_string(),
                xml.into_bytes(),
            )
        }
        _ => ("405 Method Not Allowed", String::new(), Vec::new()),
    }
}

fn percent_encode_path(rel: &str) -> String {
    rel.split('/')
        .map(|seg| {
            let mut out = String::new();
            for b in seg.as_bytes() {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                    out.push(*b as char);
                } else {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(val) = u8::from_str_radix(&input[i + 1..i + 3], 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[tokio::test]
async fn daemon_webdav_sync_and_local_webdav_backup_restore_end_to_end() {
    let temp = TempDir::new().unwrap();
    let profile = ProfilePaths::resolve(Some(&temp.path().join("profile"))).unwrap();
    let _daemon = spawn_test_daemon(&profile);
    let mut conn = connect_ready(&profile).await;

    assert!(conn.handshake.has_capability(CAPABILITY_WEBDAV_SYNC));
    assert!(conn.handshake.has_capability(CAPABILITY_BACKUP));

    // Set up Basic Auth protected mock WebDAV server.
    let auth_token = format!(
        "Basic {}",
        weftleaf_sync::encode_inline_base64(b"alice:s3cr3t-app-pw")
    );
    let dav_state = Arc::new(Mutex::new(MockDavState {
        expected_auth: Some(auth_token),
        ..Default::default()
    }));
    let dav_url = spawn_mock_webdav(Arc::clone(&dav_state)).await;

    // Create a Notes vault with UTF-8 BOM + CRLF + Chinese filename + binary attachment.
    let vault_root = temp.path().join("notes-vault");
    std::fs::create_dir_all(vault_root.join("随笔")).unwrap();
    let original_md = b"\xEF\xBB\xBF# \xE4\xB8\xBB\xE9\xA2\x98\r\nHello WebDAV!\r\n";
    let original_png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 42, 99];
    std::fs::write(vault_root.join("随笔/主文档.md"), original_md).unwrap();
    std::fs::write(vault_root.join("cover.png"), &original_png).unwrap();

    let vault = match conn
        .client
        .send_request(ServiceRequest::OpenVault {
            root_path: vault_root.to_string_lossy().into_owned(),
            kind: Some(VaultKind::Notes),
            memory_scope: None,
        })
        .await
        .unwrap()
    {
        ServiceResponse::VaultOpened(v) => v,
        other => panic!("unexpected OpenVault response: {other:?}"),
    };

    // 1. Test WebDAV connection rejects wrong password and accepts valid credentials.
    let bad_err = conn
        .client
        .send_request(ServiceRequest::TestWebDavConnection(
            WebDavTestConnectionRequest {
                server_url: dav_url.clone(),
                username: "alice".to_string(),
                password: Some("wrong".to_string()),
                remote_path: "Weftleaf/Sync".to_string(),
                fallback_vault_id: None,
                fallback_scope: None,
            },
        ))
        .await
        .unwrap_err();
    assert_eq!(bad_err.code, ErrorCode::PermissionDenied);

    let ok_probe = match conn
        .client
        .send_request(ServiceRequest::TestWebDavConnection(
            WebDavTestConnectionRequest {
                server_url: dav_url.clone(),
                username: "alice".to_string(),
                password: Some("s3cr3t-app-pw".to_string()),
                remote_path: "Weftleaf/Sync".to_string(),
                fallback_vault_id: None,
                fallback_scope: None,
            },
        ))
        .await
        .unwrap()
    {
        ServiceResponse::WebDavConnectionTested(r) => r,
        other => panic!("unexpected probe response: {other:?}"),
    };
    assert!(ok_probe.ok && ok_probe.supports_dav);

    // 2. Configure WebDAV sync & run explicit sync pass.
    let status = match conn
        .client
        .send_request(ServiceRequest::ConfigureWebDavSync(
            WebDavSyncConfigureRequest {
                vault_id: vault.vault_id,
                server_url: dav_url.clone(),
                username: "alice".to_string(),
                password: Some("s3cr3t-app-pw".to_string()),
                remote_path: "Weftleaf/Sync".to_string(),
                enabled: false, // manual pass for deterministic assertions
                sync_interval_secs: 300,
            },
        ))
        .await
        .unwrap()
    {
        ServiceResponse::WebDavSyncStatusLoaded(st) => *st,
        other => panic!("unexpected configure webdav response: {other:?}"),
    };
    assert!(status.bound && status.has_password);

    // Mutual exclusion: pairing self-hosted cloud sync while WebDAV is bound must fail.
    let mutex_err = conn
        .client
        .send_request(ServiceRequest::PairSyncVault(SyncPairingRequest {
            vault_id: vault.vault_id,
            server_url: "http://127.0.0.1:9999".to_string(),
            pairing_code: "dummy".to_string(),
            device_name: None,
            remote_vault_id: None,
        }))
        .await
        .unwrap_err();
    assert_eq!(mutex_err.code, ErrorCode::RevisionConflict);

    let sync_rep = match conn
        .client
        .send_request(ServiceRequest::TriggerWebDavSyncNow {
            vault_id: vault.vault_id,
        })
        .await
        .unwrap()
    {
        ServiceResponse::WebDavSyncTriggered(r) => *r,
        other => panic!("unexpected trigger webdav response: {other:?}"),
    };
    assert_eq!(sync_rep.uploaded, 2);
    {
        let st = dav_state.lock().unwrap();
        assert_eq!(
            st.files
                .get("Weftleaf/Sync/随笔/主文档.md")
                .map(|(b, _)| b.as_slice()),
            Some(original_md.as_slice())
        );
    }

    // 3. Configure Local + WebDAV backup with max_retention = 2 and create 3 backups to test rotation.
    let backup_dir = temp.path().join("local-backups");
    let bk_cfg = match conn
        .client
        .send_request(ServiceRequest::ConfigureBackup(ConfigureBackupRequest {
            vault_id: vault.vault_id,
            enabled: false,
            target_kind: BackupTargetKind::LocalAndWebDav,
            local_dir: backup_dir.to_string_lossy().into_owned(),
            include_attachments: true,
            interval_minutes: 60,
            max_retention: 2,
            webdav_url: Some(dav_url.clone()),
            webdav_username: Some("alice".to_string()),
            webdav_password: Some("s3cr3t-app-pw".to_string()),
            webdav_remote_path: Some("Weftleaf/Backups".to_string()),
            clear_webdav_password: false,
        }))
        .await
        .unwrap()
    {
        ServiceResponse::BackupConfigLoaded(c) => *c,
        other => panic!("unexpected ConfigureBackup response: {other:?}"),
    };
    assert!(bk_cfg.has_webdav_password);
    assert_eq!(bk_cfg.max_retention, 2);

    let mut latest_dav_name = String::new();
    for i in 1..=3 {
        let created = match conn
            .client
            .send_request(ServiceRequest::CreateBackupNow(CreateBackupRequest {
                vault_id: vault.vault_id,
                target_kind: None,
                include_attachments: None,
                label: Some(format!("run{i}")),
                output_path: None,
            }))
            .await
            .unwrap()
        {
            ServiceResponse::BackupCreated(r) => *r,
            other => panic!("unexpected CreateBackupNow response: {other:?}"),
        };
        assert!(created.local_backup.is_some());
        let dav_rec = created.webdav_backup.expect("webdav backup must exist");
        latest_dav_name = dav_rec.file_name;
        if i == 3 {
            assert_eq!(created.pruned_local_count, 1);
            assert_eq!(created.pruned_webdav_count, 1);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let listed = match conn
        .client
        .send_request(ServiceRequest::ListBackups(ListBackupsRequest {
            vault_id: vault.vault_id,
            include_webdav: true,
        }))
        .await
        .unwrap()
    {
        ServiceResponse::BackupsListed(l) => *l,
        other => panic!("unexpected ListBackups response: {other:?}"),
    };
    assert_eq!(listed.local_backups.len(), 2);
    assert_eq!(listed.webdav_backups.len(), 2);
    assert!(listed.webdav_error.is_none());

    // 4. Restore directly from WebDAV backup into a NEW vault and verify lossless bytes!
    let restored_new_root = temp.path().join("restored-from-webdav");
    let restore_new = match conn
        .client
        .send_request(ServiceRequest::RestoreBackup(RestoreBackupRequest {
            vault_id: Some(vault.vault_id),
            location: BackupLocation::WebDav,
            backup_path_or_name: latest_dav_name.clone(),
            mode: BackupRestoreMode::NewVault,
            target_root_path: Some(restored_new_root.to_string_lossy().into_owned()),
            new_vault_name: Some("从WebDAV恢复的新库".to_string()),
        }))
        .await
        .unwrap()
    {
        ServiceResponse::BackupRestored(r) => *r,
        other => panic!("unexpected RestoreBackup response: {other:?}"),
    };
    assert_eq!(restore_new.restored_files, 2);
    assert_eq!(
        std::fs::read(restored_new_root.join("随笔/主文档.md")).unwrap(),
        original_md
    );
    assert_eq!(
        std::fs::read(restored_new_root.join("cover.png")).unwrap(),
        original_png
    );

    // 5. Mutate original vault + add stale file, then OverwriteExisting restore from WebDAV.
    // Must create automatic PreRestore local safety backup + archive stale file to `.weftleaf/trash/`.
    std::fs::write(vault_root.join("随笔/主文档.md"), b"corrupted").unwrap();
    std::fs::write(vault_root.join("stale-note.md"), b"do not lose me").unwrap();

    let restore_over = match conn
        .client
        .send_request(ServiceRequest::RestoreBackup(RestoreBackupRequest {
            vault_id: Some(vault.vault_id),
            location: BackupLocation::WebDav,
            backup_path_or_name: latest_dav_name,
            mode: BackupRestoreMode::OverwriteExisting,
            target_root_path: None,
            new_vault_name: None,
        }))
        .await
        .unwrap()
    {
        ServiceResponse::BackupRestored(r) => *r,
        other => panic!("unexpected overwrite RestoreBackup response: {other:?}"),
    };
    let safety = restore_over
        .safety_backup
        .expect("overwrite restore MUST create pre-restore safety backup");
    assert!(Path::new(&safety.storage_path).exists());
    assert_eq!(restore_over.archived_stale_files, 1);
    assert_eq!(
        std::fs::read(vault_root.join("随笔/主文档.md")).unwrap(),
        original_md
    );
    assert!(!vault_root.join("stale-note.md").exists());

    // 6. Unbind WebDAV sync cleanly and verify local notes untouched.
    let _ = conn
        .client
        .send_request(ServiceRequest::UnbindWebDavSync(WebDavSyncUnbindRequest {
            vault_id: vault.vault_id,
        }))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(vault_root.join("随笔/主文档.md")).unwrap(),
        original_md
    );

    // Ensure password file was removed on unbind.
    assert!(
        !profile
            .webdav_credentials_dir()
            .join(format!("{}.sync.secret", vault.vault_id))
            .exists()
    );
}

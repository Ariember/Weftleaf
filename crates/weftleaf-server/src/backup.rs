use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::blob_store::{BlobStore, LocalBlobStore};
use crate::db::ServerDb;
use crate::error::ServerError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupManifest {
    pub format_version: u32,
    pub server_id: String,
    pub created_at_ms: i64,
    pub vault_count: usize,
    pub blob_count: usize,
}

#[derive(Debug, Clone)]
pub struct RestoreReport {
    pub vaults_rotated: usize,
    pub verified_active_objects: usize,
}

/// Performs an online consistent backup using SQLite Online Backup API (safe while `serve` and WAL
/// are active), copying `server.key` and all active/reachable blobs.
pub fn backup_server(data_dir: &Path, out_dir: &Path) -> Result<BackupManifest, ServerError> {
    fs::create_dir_all(out_dir)?;
    let db = ServerDb::open(data_dir)?;
    let store = LocalBlobStore::new(data_dir)?;

    let out_db = out_dir.join("server.sqlite");
    db.online_backup_to(&out_db)?;

    // Copy server.key
    let src_key = data_dir.join("server.key");
    if src_key.is_file() {
        fs::copy(&src_key, out_dir.join("server.key"))?;
    }

    // Read snapshot DB (the backup copy itself!) so blob list is 100% consistent with snapshot.
    let snap_db = ServerDb::open_readonly_file(&out_db)?;
    let vaults = snap_db.list_vaults()?;
    let active_blobs = snap_db.list_all_active_blobs()?;

    let out_store = LocalBlobStore::new(out_dir)?;
    for (vault_id, blob_id) in &active_blobs {
        let src = store.blob_disk_path(*vault_id, blob_id)?;
        let dst = out_store.blob_disk_path(*vault_id, blob_id)?;
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        if src.is_file() {
            fs::copy(&src, &dst)?;
        } else {
            return Err(ServerError::NotFound(format!(
                "backup failed: referenced blob {blob_id} in vault {vault_id} missing on disk"
            )));
        }
    }

    let manifest = BackupManifest {
        format_version: 1,
        server_id: db.server_id().to_string(),
        created_at_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0),
        vault_count: vaults.len(),
        blob_count: active_blobs.len(),
    };
    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|err| ServerError::Internal(format!("serialize manifest: {err}")))?;
    fs::write(out_dir.join("backup-manifest.json"), manifest_json)?;
    Ok(manifest)
}

/// Restores `/data` from a backup directory, verifies BLAKE3 integrity of every active object's
/// blob, and **forces a fresh `vault_epoch` on every vault** so existing clients safely re-bootstrap
/// while retaining any unsubmitted local outbox edits.
pub fn restore_server(from_dir: &Path, data_dir: &Path) -> Result<RestoreReport, ServerError> {
    let manifest_path = from_dir.join("backup-manifest.json");
    if !manifest_path.is_file() {
        return Err(ServerError::BadRequest(format!(
            "backup-manifest.json not found in {}",
            from_dir.display()
        )));
    }
    let backup_db = from_dir.join("server.sqlite");
    if !backup_db.is_file() {
        return Err(ServerError::BadRequest(
            "server.sqlite not found in backup directory".to_string(),
        ));
    }

    fs::create_dir_all(data_dir)?;
    // Refuse to restore over a live WAL/SHM that cannot be removed (server must be stopped first).
    for sidecar in ["server.sqlite-wal", "server.sqlite-shm"] {
        let p = data_dir.join(sidecar);
        if p.exists() {
            fs::remove_file(&p).map_err(|err| {
                ServerError::BadRequest(format!(
                    "cannot remove `{sidecar}` before restore (stop weftleaf-server first): {err}"
                ))
            })?;
        }
    }
    fs::copy(&backup_db, data_dir.join("server.sqlite"))?;

    let backup_key = from_dir.join("server.key");
    if backup_key.is_file() {
        fs::copy(&backup_key, data_dir.join("server.key"))?;
    }

    // Copy blobs from backup into data_dir/blobs.
    let from_blobs = from_dir.join("blobs");
    let to_blobs = data_dir.join("blobs");
    if to_blobs.exists() {
        fs::remove_dir_all(&to_blobs)?;
    }
    if from_blobs.is_dir() {
        copy_dir_recursive(&from_blobs, &to_blobs)?;
    } else {
        fs::create_dir_all(&to_blobs)?;
    }

    let db = ServerDb::open(data_dir)?;
    let store = LocalBlobStore::new(data_dir)?;

    // Verify integrity of all active vault objects.
    let active_objects = db.list_all_active_object_blobs()?;
    for (vault_id, blob_id, enc_mode) in &active_objects {
        store.verify_blob_integrity(*vault_id, blob_id, enc_mode)?;
    }

    // Mandatory safety invariant: rotate `vault_epoch` for every vault on restore!
    let vaults_rotated = db.rotate_all_vault_epochs()?;

    Ok(RestoreReport {
        vaults_rotated,
        verified_active_objects: active_objects.len(),
    })
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), ServerError> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else if ty.is_file() {
            fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}

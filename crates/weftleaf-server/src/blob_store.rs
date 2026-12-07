use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use weftleaf_core::{SourceRevision, VaultId};
use weftleaf_sync::{ENC_MODE_PLAIN_V1, validate_blob_id};

use crate::error::ServerError;

/// Storage abstraction for vault-scoped immutable CAS blobs and multipart upload staging.
///
/// Implemented by [`LocalBlobStore`] for single-container `/data` deployment; structured so an
/// S3/R2 adapter can be added without modifying protocol handlers.
pub trait BlobStore: Send + Sync {
    fn check_ready(&self) -> bool;

    fn blob_exists(&self, vault_id: VaultId, blob_id: &str) -> Result<bool, ServerError>;

    fn blob_size(&self, vault_id: VaultId, blob_id: &str) -> Result<Option<u64>, ServerError>;

    fn put_blob(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        enc_mode: &str,
        bytes: &[u8],
    ) -> Result<u64, ServerError>;

    fn read_blob(&self, vault_id: VaultId, blob_id: &str) -> Result<Vec<u8>, ServerError>;

    fn read_blob_range(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        start: u64,
        end_inclusive: u64,
    ) -> Result<(Vec<u8>, u64), ServerError>;

    fn write_upload_part(
        &self,
        upload_id: &str,
        part_no: u32,
        bytes: &[u8],
    ) -> Result<String, ServerError>;

    fn assemble_upload_parts(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        enc_mode: &str,
        upload_id: &str,
        part_numbers: &[u32],
        expected_size: u64,
    ) -> Result<u64, ServerError>;

    fn delete_blob(&self, vault_id: VaultId, blob_id: &str) -> Result<(), ServerError>;

    fn cleanup_upload(&self, upload_id: &str) -> Result<(), ServerError>;

    fn verify_blob_integrity(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        enc_mode: &str,
    ) -> Result<(), ServerError>;
}

/// Vault-isolated local filesystem CAS store under `<data_dir>/blobs/<vault_id>/<prefix2>/<file>`
/// and `<data_dir>/uploads/<upload_id>/`.
#[derive(Debug, Clone)]
pub struct LocalBlobStore {
    blobs_dir: PathBuf,
    uploads_dir: PathBuf,
}

impl LocalBlobStore {
    pub fn new(data_dir: &Path) -> Result<Self, ServerError> {
        let blobs_dir = data_dir.join("blobs");
        let uploads_dir = data_dir.join("uploads");
        fs::create_dir_all(&blobs_dir)?;
        fs::create_dir_all(&uploads_dir)?;
        Ok(Self {
            blobs_dir,
            uploads_dir,
        })
    }

    pub fn blobs_root(&self) -> &Path {
        &self.blobs_dir
    }

    pub fn blob_disk_path(&self, vault_id: VaultId, blob_id: &str) -> Result<PathBuf, ServerError> {
        // Ensure blob_id has no traversal or unsafe path characters.
        validate_blob_id(blob_id, "opaque").map_err(ServerError::BadRequest)?;
        let safe_filename = encode_blob_filename(blob_id);
        let prefix = blob_prefix2(blob_id);
        Ok(self
            .blobs_dir
            .join(vault_id.to_string())
            .join(prefix)
            .join(safe_filename))
    }

    fn upload_dir(&self, upload_id: &str) -> Result<PathBuf, ServerError> {
        if upload_id.is_empty()
            || !upload_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(ServerError::BadRequest("invalid upload_id".to_string()));
        }
        Ok(self.uploads_dir.join(upload_id))
    }
}

impl BlobStore for LocalBlobStore {
    fn check_ready(&self) -> bool {
        self.blobs_dir.is_dir() && self.uploads_dir.is_dir()
    }

    fn blob_exists(&self, vault_id: VaultId, blob_id: &str) -> Result<bool, ServerError> {
        let path = self.blob_disk_path(vault_id, blob_id)?;
        Ok(path.is_file())
    }

    fn blob_size(&self, vault_id: VaultId, blob_id: &str) -> Result<Option<u64>, ServerError> {
        let path = self.blob_disk_path(vault_id, blob_id)?;
        match fs::metadata(path) {
            Ok(meta) if meta.is_file() => Ok(Some(meta.len())),
            Ok(_) => Ok(None),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(ServerError::from(err)),
        }
    }

    fn put_blob(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        enc_mode: &str,
        bytes: &[u8],
    ) -> Result<u64, ServerError> {
        validate_blob_id(blob_id, enc_mode).map_err(ServerError::BadRequest)?;
        if enc_mode == ENC_MODE_PLAIN_V1 {
            let actual = SourceRevision::from_bytes(bytes);
            if actual.as_str() != blob_id {
                return Err(ServerError::BadRequest(format!(
                    "blob content hash mismatch: expected {blob_id}, got {actual}"
                )));
            }
        }
        let dest = self.blob_disk_path(vault_id, blob_id)?;
        if dest.is_file() {
            return Ok(bytes.len() as u64);
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = dest.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
        {
            let mut f = File::create(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
        }
        if dest.is_file() {
            let _ = fs::remove_file(&tmp);
        } else {
            fs::rename(&tmp, &dest)?;
            sync_dir(dest.parent())?;
        }
        Ok(bytes.len() as u64)
    }

    fn read_blob(&self, vault_id: VaultId, blob_id: &str) -> Result<Vec<u8>, ServerError> {
        let path = self.blob_disk_path(vault_id, blob_id)?;
        match fs::read(&path) {
            Ok(bytes) => Ok(bytes),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Err(ServerError::NotFound(format!("blob {blob_id} not found")))
            }
            Err(err) => Err(ServerError::from(err)),
        }
    }

    fn read_blob_range(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        start: u64,
        end_inclusive: u64,
    ) -> Result<(Vec<u8>, u64), ServerError> {
        let path = self.blob_disk_path(vault_id, blob_id)?;
        let mut f = match File::open(&path) {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(ServerError::NotFound(format!("blob {blob_id} not found")));
            }
            Err(err) => return Err(ServerError::from(err)),
        };
        let total = f.metadata()?.len();
        if total == 0 {
            if start == 0 {
                return Ok((Vec::new(), 0));
            }
            return Err(ServerError::RangeNotSatisfiable(
                "cannot satisfy range on empty blob".to_string(),
            ));
        }
        if start >= total || end_inclusive < start {
            return Err(ServerError::RangeNotSatisfiable(format!(
                "range {start}-{end_inclusive} out of bounds for size {total}"
            )));
        }
        let clamped_end = end_inclusive.min(total - 1);
        let len = usize::try_from(clamped_end - start + 1)
            .map_err(|_| ServerError::BadRequest("requested range too large".to_string()))?;
        f.seek(SeekFrom::Start(start))?;
        let mut buf = vec![0u8; len];
        f.read_exact(&mut buf)?;
        Ok((buf, total))
    }

    fn write_upload_part(
        &self,
        upload_id: &str,
        part_no: u32,
        bytes: &[u8],
    ) -> Result<String, ServerError> {
        let dir = self.upload_dir(upload_id)?;
        fs::create_dir_all(&dir)?;
        let part_hash = SourceRevision::from_bytes(bytes).as_str().to_string();
        let dest = dir.join(format!("part-{part_no:06}.bin"));
        if dest.is_file() {
            let existing = fs::read(&dest)?;
            let existing_hash = SourceRevision::from_bytes(&existing).as_str().to_string();
            if existing_hash == part_hash {
                return Ok(part_hash);
            }
            return Err(ServerError::PartConflict(format!(
                "part {part_no} already uploaded with different content"
            )));
        }
        let tmp = dir.join(format!(".part-{part_no:06}.{}.tmp", uuid::Uuid::new_v4()));
        {
            let mut f = File::create(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
        }
        fs::rename(&tmp, &dest)?;
        Ok(part_hash)
    }

    fn assemble_upload_parts(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        enc_mode: &str,
        upload_id: &str,
        part_numbers: &[u32],
        expected_size: u64,
    ) -> Result<u64, ServerError> {
        validate_blob_id(blob_id, enc_mode).map_err(ServerError::BadRequest)?;
        let upload_dir = self.upload_dir(upload_id)?;
        let dest = self.blob_disk_path(vault_id, blob_id)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = dest.with_extension(format!("assemble-{}.tmp", uuid::Uuid::new_v4()));
        let mut hasher = blake3::Hasher::new();
        let mut total_written = 0u64;
        {
            let mut out = File::create(&tmp)?;
            let mut buf = vec![0u8; 64 * 1024];
            for &part_no in part_numbers {
                let part_path = upload_dir.join(format!("part-{part_no:06}.bin"));
                let mut part_file = File::open(&part_path).map_err(|_| {
                    ServerError::BadRequest(format!("missing uploaded part {part_no}"))
                })?;
                loop {
                    let n = part_file.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    out.write_all(&buf[..n])?;
                    hasher.update(&buf[..n]);
                    total_written = total_written.saturating_add(n as u64);
                }
            }
            out.sync_all()?;
        }

        if total_written != expected_size {
            let _ = fs::remove_file(&tmp);
            return Err(ServerError::BadRequest(format!(
                "assembled upload size mismatch: expected {expected_size}, got {total_written}"
            )));
        }

        if enc_mode == ENC_MODE_PLAIN_V1 {
            let actual = format!("b3:{}", hasher.finalize().to_hex());
            if actual != blob_id {
                let _ = fs::remove_file(&tmp);
                return Err(ServerError::BadRequest(format!(
                    "assembled upload BLAKE3 mismatch: expected {blob_id}, got {actual}"
                )));
            }
        }

        if dest.is_file() {
            let _ = fs::remove_file(&tmp);
        } else {
            fs::rename(&tmp, &dest)?;
            sync_dir(dest.parent())?;
        }
        let _ = fs::remove_dir_all(&upload_dir);
        Ok(total_written)
    }

    fn delete_blob(&self, vault_id: VaultId, blob_id: &str) -> Result<(), ServerError> {
        let path = self.blob_disk_path(vault_id, blob_id)?;
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(ServerError::from(err)),
        }
    }

    fn cleanup_upload(&self, upload_id: &str) -> Result<(), ServerError> {
        let dir = self.upload_dir(upload_id)?;
        match fs::remove_dir_all(dir) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(ServerError::from(err)),
        }
    }

    fn verify_blob_integrity(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        enc_mode: &str,
    ) -> Result<(), ServerError> {
        let path = self.blob_disk_path(vault_id, blob_id)?;
        if !path.is_file() {
            return Err(ServerError::NotFound(format!(
                "missing blob {blob_id} in vault {vault_id}"
            )));
        }
        if enc_mode == ENC_MODE_PLAIN_V1 {
            let mut f = File::open(&path)?;
            let mut hasher = blake3::Hasher::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            let actual = format!("b3:{}", hasher.finalize().to_hex());
            if actual != blob_id {
                return Err(ServerError::Internal(format!(
                    "corrupted blob {blob_id} in vault {vault_id}: actual hash {actual}"
                )));
            }
        }
        Ok(())
    }
}

/// Converts protocol `blob_id` (such as `b3:<hex>`) into a filesystem-safe filename on Windows & POSIX.
pub fn encode_blob_filename(blob_id: &str) -> String {
    blob_id.replace(':', "_")
}

fn blob_prefix2(blob_id: &str) -> String {
    let body = blob_id.strip_prefix("b3:").unwrap_or(blob_id);
    if body.len() >= 2 && body.is_ascii() {
        body[..2].to_ascii_lowercase()
    } else {
        "00".to_string()
    }
}

fn sync_dir(dir: Option<&Path>) -> Result<(), ServerError> {
    #[cfg(unix)]
    if let Some(d) = dir {
        let f = File::open(d)?;
        f.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

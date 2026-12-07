use std::fs;
use std::path::Path;
use std::str::FromStr;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, backup::Backup, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use weftleaf_core::{OperationId, SourceId, VaultId, compute_path_fold_key};
use weftleaf_sync::{
    BootstrapObject, BootstrapResponse, ChangeKind, ChangesQuery, ChangesResponse, CommitReceipt,
    CommitRequest, ConflictCode, ConflictObjectSnapshot, ConflictResponse, DEFAULT_PAGE_LIMIT,
    DEFAULT_PART_SIZE, ENC_MODE_PLAIN_V1, MAX_PAGE_LIMIT, PairDeviceResponse, SyncChange,
    UploadControlResponse, UploadPartInfo, VaultSummaryDto, compute_commit_request_hash,
};

use crate::error::ServerError;

pub const SERVER_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone)]
pub struct VaultInfo {
    pub vault_id: VaultId,
    pub display_name: String,
    pub vault_epoch: String,
    pub enc_mode: String,
    pub latest_cursor: u64,
    pub min_retained_cursor: u64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub device_id: String,
    pub device_name: String,
    pub vault_ids: Vec<VaultId>,
    pub is_admin: bool,
    pub created_at_ms: i64,
    pub revoked_at_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct PairingCodeResult {
    pub code: String,
    pub server_id: String,
    pub vault_ids: Vec<VaultId>,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Default)]
pub struct GcReport {
    pub marked_count: usize,
    pub unmarked_count: usize,
    pub quarantined_blobs: Vec<(VaultId, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DeviceScopes {
    vault_ids: Vec<VaultId>,
    #[serde(default)]
    admin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PageTokenPayload {
    vault_id: VaultId,
    vault_epoch: String,
    watermark_cursor: u64,
    last_source_id: SourceId,
}

pub struct ServerDb {
    conn: Mutex<Connection>,
    server_key: [u8; 32],
    server_id: String,
}

impl ServerDb {
    pub fn open(data_dir: &Path) -> Result<Self, ServerError> {
        fs::create_dir_all(data_dir)?;
        let server_key = load_or_create_server_key(&data_dir.join("server.key"))?;
        let db_path = data_dir.join("server.sqlite");
        let conn = Connection::open(&db_path)?;
        configure_connection(&conn)?;
        run_migrations(&conn)?;
        let server_id = ensure_server_id(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            server_key,
            server_id,
        })
    }

    pub fn open_readonly_file(db_path: &Path) -> Result<Self, ServerError> {
        let conn = Connection::open(db_path)?;
        let server_id: String = conn
            .query_row(
                "SELECT value FROM server_meta WHERE key = 'server_id'",
                [],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_default();
        Ok(Self {
            conn: Mutex::new(conn),
            server_key: [0u8; 32],
            server_id,
        })
    }

    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    pub fn check_ready(&self) -> bool {
        let Ok(conn) = self.conn.lock() else {
            return false;
        };
        conn.query_row("SELECT 1", [], |row| row.get::<_, i64>(0))
            .is_ok()
    }

    pub fn online_backup_to(&self, dest_path: &Path) -> Result<(), ServerError> {
        let conn = self.lock_conn()?;
        let mut dst = Connection::open(dest_path)?;
        let backup = Backup::new(&conn, &mut dst)?;
        backup.run_to_completion(128, Duration::from_millis(5), None)?;
        Ok(())
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, ServerError> {
        self.conn
            .lock()
            .map_err(|_| ServerError::Internal("server sqlite mutex poisoned".to_string()))
    }

    fn hash_secret(&self, secret: &str) -> String {
        let hash = blake3::keyed_hash(&self.server_key, secret.as_bytes());
        hash.to_hex().to_string()
    }

    fn sign_page_token(&self, payload: &PageTokenPayload) -> Result<String, ServerError> {
        let json = serde_json::to_vec(payload)
            .map_err(|err| ServerError::Internal(format!("serialize page token: {err}")))?;
        let encoded = URL_SAFE_NO_PAD.encode(&json);
        let mac = blake3::keyed_hash(&self.server_key, encoded.as_bytes()).to_hex();
        Ok(format!("{encoded}.{mac}"))
    }

    fn verify_page_token(&self, token: &str) -> Result<PageTokenPayload, ServerError> {
        let Some((encoded, mac)) = token.split_once('.') else {
            return Err(ServerError::BadRequest("malformed page_token".to_string()));
        };
        let expected_mac = blake3::keyed_hash(&self.server_key, encoded.as_bytes()).to_hex();
        if mac != expected_mac.as_str() {
            return Err(ServerError::BadRequest(
                "invalid page_token signature".to_string(),
            ));
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| ServerError::BadRequest("invalid page_token base64".to_string()))?;
        serde_json::from_slice(&bytes)
            .map_err(|_| ServerError::BadRequest("invalid page_token payload".to_string()))
    }

    // ── Vault Management ─────────────────────────────────────────────────────

    pub fn create_vault(&self, display_name: &str) -> Result<VaultInfo, ServerError> {
        let vault_id = VaultId::new();
        let vault_epoch = generate_epoch();
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO vaults (
                vault_id, display_name, vault_epoch, enc_mode,
                latest_cursor, min_retained_cursor, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, 0, 0, ?5)",
            params![
                vault_id.to_string(),
                display_name,
                &vault_epoch,
                ENC_MODE_PLAIN_V1,
                now
            ],
        )?;
        Ok(VaultInfo {
            vault_id,
            display_name: display_name.to_string(),
            vault_epoch,
            enc_mode: ENC_MODE_PLAIN_V1.to_string(),
            latest_cursor: 0,
            min_retained_cursor: 0,
            created_at_ms: now,
        })
    }

    pub fn list_vaults(&self) -> Result<Vec<VaultInfo>, ServerError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT vault_id, display_name, vault_epoch, enc_mode,
                    latest_cursor, min_retained_cursor, created_at_ms
             FROM vaults
             ORDER BY created_at_ms ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in rows {
            let (vid, name, epoch, enc_mode, latest, min_ret, created) = item?;
            out.push(VaultInfo {
                vault_id: parse_vault_id(&vid)?,
                display_name: name,
                vault_epoch: epoch,
                enc_mode,
                latest_cursor: u64::try_from(latest).unwrap_or(0),
                min_retained_cursor: u64::try_from(min_ret).unwrap_or(0),
                created_at_ms: created,
            });
        }
        Ok(out)
    }

    pub fn get_vault(&self, vault_id: VaultId) -> Result<VaultInfo, ServerError> {
        let conn = self.lock_conn()?;
        query_vault_tx(&conn, vault_id)
    }

    pub fn find_vault_by_id_or_name(&self, id_or_name: &str) -> Result<VaultInfo, ServerError> {
        if let Ok(vid) = VaultId::from_str(id_or_name) {
            return self.get_vault(vid);
        }
        let vaults = self.list_vaults()?;
        vaults
            .into_iter()
            .find(|v| v.display_name == id_or_name)
            .ok_or_else(|| ServerError::NotFound(format!("vault `{id_or_name}` not found")))
    }

    pub fn set_min_retained_cursor(
        &self,
        vault_id: VaultId,
        min_retained_cursor: u64,
    ) -> Result<(), ServerError> {
        let conn = self.lock_conn()?;
        let updated = conn.execute(
            "UPDATE vaults SET min_retained_cursor = ?1 WHERE vault_id = ?2",
            params![
                i64::try_from(min_retained_cursor).unwrap_or(i64::MAX),
                vault_id.to_string()
            ],
        )?;
        if updated == 0 {
            return Err(ServerError::NotFound(format!("vault {vault_id} not found")));
        }
        Ok(())
    }

    pub fn rotate_all_vault_epochs(&self) -> Result<usize, ServerError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let vault_ids: Vec<String> = {
            let mut stmt = tx.prepare("SELECT vault_id FROM vaults")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            let mut v = Vec::new();
            for item in rows {
                v.push(item?);
            }
            v
        };
        for vid in &vault_ids {
            let new_epoch = generate_epoch();
            tx.execute(
                "UPDATE vaults SET vault_epoch = ?1 WHERE vault_id = ?2",
                params![new_epoch, vid],
            )?;
        }
        tx.commit()?;
        Ok(vault_ids.len())
    }

    // ── Pairing & Device Auth ────────────────────────────────────────────────

    pub fn create_pairing_code(
        &self,
        vault_ids: Vec<VaultId>,
        ttl_secs: u64,
    ) -> Result<PairingCodeResult, ServerError> {
        if vault_ids.is_empty() {
            return Err(ServerError::BadRequest(
                "pairing code requires at least one vault".to_string(),
            ));
        }
        let code = format!(
            "wl_{}{}",
            Uuid::new_v4().simple(),
            &Uuid::new_v4().simple().to_string()[..12]
        );
        let code_hash = self.hash_secret(&code);
        let now = now_unix_ms();
        let expires_at_ms = now.saturating_add((ttl_secs as i64).saturating_mul(1000));
        let scopes = DeviceScopes {
            vault_ids: vault_ids.clone(),
            admin: false,
        };
        let scopes_json = serde_json::to_string(&scopes)
            .map_err(|err| ServerError::Internal(format!("serialize scopes: {err}")))?;

        let conn = self.lock_conn()?;
        for vid in &vault_ids {
            let _ = query_vault_tx(&conn, *vid)?;
        }
        conn.execute(
            "INSERT INTO pairing_codes (code_hash, vault_scopes_json, expires_at_ms, used_at_ms)
             VALUES (?1, ?2, ?3, NULL)",
            params![code_hash, scopes_json, expires_at_ms],
        )?;

        Ok(PairingCodeResult {
            code,
            server_id: self.server_id.clone(),
            vault_ids,
            expires_at_ms,
        })
    }

    pub fn redeem_pairing_code(
        &self,
        code: &str,
        device_name: &str,
    ) -> Result<PairDeviceResponse, ServerError> {
        let code_hash = self.hash_secret(code.trim());
        let now = now_unix_ms();
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let row: Option<(String, i64, Option<i64>)> = tx
            .query_row(
                "SELECT vault_scopes_json, expires_at_ms, used_at_ms
                 FROM pairing_codes
                 WHERE code_hash = ?1",
                params![&code_hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;

        let Some((scopes_json, expires_at_ms, used_at_ms)) = row else {
            return Err(ServerError::Unauthorized(
                "invalid pairing code".to_string(),
            ));
        };
        if used_at_ms.is_some() {
            return Err(ServerError::Unauthorized(
                "pairing code already used".to_string(),
            ));
        }
        if now > expires_at_ms {
            return Err(ServerError::Unauthorized(
                "pairing code expired".to_string(),
            ));
        }

        let updated = tx.execute(
            "UPDATE pairing_codes SET used_at_ms = ?1
             WHERE code_hash = ?2 AND used_at_ms IS NULL",
            params![now, &code_hash],
        )?;
        if updated != 1 {
            return Err(ServerError::Unauthorized(
                "pairing code already redeemed".to_string(),
            ));
        }

        let scopes: DeviceScopes = serde_json::from_str(&scopes_json)
            .map_err(|err| ServerError::Internal(format!("corrupt scopes json: {err}")))?;
        let device_id = format!("dev_{}", Uuid::new_v4());
        let device_token = format!("wlt_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let token_hash = self.hash_secret(&device_token);

        tx.execute(
            "INSERT INTO devices (
                device_id, device_name, token_hash, scopes_json, created_at_ms, revoked_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
            params![device_id, device_name, token_hash, scopes_json, now],
        )?;

        let mut vaults = Vec::with_capacity(scopes.vault_ids.len());
        for vid in &scopes.vault_ids {
            let v = query_vault_tx(&tx, *vid)?;
            vaults.push(VaultSummaryDto {
                vault_id: v.vault_id,
                display_name: v.display_name,
                vault_epoch: v.vault_epoch,
                enc_mode: v.enc_mode,
            });
        }

        tx.commit()?;
        Ok(PairDeviceResponse {
            device_id,
            device_token,
            server_id: self.server_id.clone(),
            vaults,
        })
    }

    pub fn authenticate_device(&self, raw_token: &str) -> Result<DeviceInfo, ServerError> {
        let token_hash = self.hash_secret(raw_token);
        let conn = self.lock_conn()?;
        let row: Option<(String, String, String, i64, Option<i64>)> = conn
            .query_row(
                "SELECT device_id, device_name, scopes_json, created_at_ms, revoked_at_ms
                 FROM devices
                 WHERE token_hash = ?1",
                params![token_hash],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((device_id, device_name, scopes_json, created_at_ms, revoked_at_ms)) = row else {
            return Err(ServerError::Unauthorized(
                "invalid device token".to_string(),
            ));
        };
        if revoked_at_ms.is_some() {
            return Err(ServerError::Unauthorized(
                "device token has been revoked".to_string(),
            ));
        }
        let scopes: DeviceScopes = serde_json::from_str(&scopes_json)
            .map_err(|err| ServerError::Internal(format!("corrupt device scopes: {err}")))?;
        Ok(DeviceInfo {
            device_id,
            device_name,
            vault_ids: scopes.vault_ids,
            is_admin: scopes.admin,
            created_at_ms,
            revoked_at_ms,
        })
    }

    pub fn list_devices(&self) -> Result<Vec<DeviceInfo>, ServerError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT device_id, device_name, scopes_json, created_at_ms, revoked_at_ms
             FROM devices
             ORDER BY created_at_ms ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<i64>>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in rows {
            let (device_id, device_name, scopes_json, created_at_ms, revoked_at_ms) = item?;
            let scopes: DeviceScopes = serde_json::from_str(&scopes_json)
                .map_err(|err| ServerError::Internal(format!("corrupt device scopes: {err}")))?;
            out.push(DeviceInfo {
                device_id,
                device_name,
                vault_ids: scopes.vault_ids,
                is_admin: scopes.admin,
                created_at_ms,
                revoked_at_ms,
            });
        }
        Ok(out)
    }

    pub fn revoke_device(&self, device_id: &str) -> Result<(), ServerError> {
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        let updated = conn.execute(
            "UPDATE devices SET revoked_at_ms = COALESCE(revoked_at_ms, ?1)
             WHERE device_id = ?2",
            params![now, device_id],
        )?;
        if updated == 0 {
            return Err(ServerError::NotFound(format!(
                "device `{device_id}` not found"
            )));
        }
        Ok(())
    }

    // ── Blobs & Multipart Uploads ────────────────────────────────────────────

    pub fn register_active_blob(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        byte_length: u64,
    ) -> Result<(), ServerError> {
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO vault_blobs (vault_id, blob_id, byte_length, state, created_at_ms, gc_marked_at_ms)
             VALUES (?1, ?2, ?3, 'active', ?4, NULL)
             ON CONFLICT(vault_id, blob_id) DO UPDATE SET
                byte_length = excluded.byte_length,
                state = 'active',
                gc_marked_at_ms = NULL",
            params![
                vault_id.to_string(),
                blob_id,
                i64::try_from(byte_length).unwrap_or(i64::MAX),
                now
            ],
        )?;
        Ok(())
    }

    pub fn is_blob_active(&self, vault_id: VaultId, blob_id: &str) -> Result<bool, ServerError> {
        let conn = self.lock_conn()?;
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM vault_blobs
                 WHERE vault_id = ?1 AND blob_id = ?2 AND state = 'active'",
                params![vault_id.to_string(), blob_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub fn find_missing_blobs(
        &self,
        vault_id: VaultId,
        blob_ids: &[String],
    ) -> Result<Vec<String>, ServerError> {
        let conn = self.lock_conn()?;
        let vid = vault_id.to_string();
        let mut stmt = conn.prepare_cached(
            "SELECT 1 FROM vault_blobs
             WHERE vault_id = ?1 AND blob_id = ?2 AND state = 'active'",
        )?;
        let mut missing = Vec::new();
        for bid in blob_ids {
            let exists: Option<i64> = stmt
                .query_row(params![&vid, bid], |row| row.get(0))
                .optional()?;
            if exists.is_none() {
                missing.push(bid.clone());
            }
        }
        Ok(missing)
    }

    pub fn begin_upload_session(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        expected_size: u64,
        preferred_part_size: Option<u64>,
    ) -> Result<UploadControlResponse, ServerError> {
        let upload_id = format!("up_{}", Uuid::new_v4().simple());
        let part_size = preferred_part_size
            .unwrap_or(DEFAULT_PART_SIZE)
            .clamp(1024, 64 * 1024 * 1024);
        let now = now_unix_ms();
        let expires_at_ms = now.saturating_add(24 * 60 * 60 * 1000);
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO upload_sessions (
                upload_id, vault_id, blob_id, expected_size, part_size, expires_at_ms, status
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'open')",
            params![
                &upload_id,
                vault_id.to_string(),
                blob_id,
                i64::try_from(expected_size).unwrap_or(i64::MAX),
                i64::try_from(part_size).unwrap_or(i64::MAX),
                expires_at_ms,
            ],
        )?;
        Ok(UploadControlResponse {
            upload_id,
            vault_id,
            blob_id: blob_id.to_string(),
            expected_size,
            part_size,
            status: "open".to_string(),
            expires_at_ms,
            completed_parts: Vec::new(),
        })
    }

    pub fn get_upload_session(
        &self,
        vault_id: VaultId,
        upload_id: &str,
    ) -> Result<UploadControlResponse, ServerError> {
        let conn = self.lock_conn()?;
        let row: Option<(String, String, i64, i64, i64, String)> = conn
            .query_row(
                "SELECT vault_id, blob_id, expected_size, part_size, expires_at_ms, status
                 FROM upload_sessions
                 WHERE upload_id = ?1",
                params![upload_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((vid_str, blob_id, expected_size, part_size, expires_at_ms, status)) = row else {
            return Err(ServerError::NotFound(format!(
                "upload session `{upload_id}` not found"
            )));
        };
        if vid_str != vault_id.to_string() {
            return Err(ServerError::Forbidden(
                "upload session belongs to another vault".to_string(),
            ));
        }
        let mut stmt = conn.prepare(
            "SELECT part_no, byte_length, part_hash
             FROM upload_parts
             WHERE upload_id = ?1
             ORDER BY part_no ASC",
        )?;
        let rows = stmt.query_map(params![upload_id], |row| {
            Ok(UploadPartInfo {
                part_no: u32::try_from(row.get::<_, i64>(0)?).unwrap_or(0),
                byte_length: u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                part_hash: row.get(2)?,
            })
        })?;
        let mut completed_parts = Vec::new();
        for item in rows {
            completed_parts.push(item?);
        }
        Ok(UploadControlResponse {
            upload_id: upload_id.to_string(),
            vault_id,
            blob_id,
            expected_size: u64::try_from(expected_size).unwrap_or(0),
            part_size: u64::try_from(part_size).unwrap_or(DEFAULT_PART_SIZE),
            status,
            expires_at_ms,
            completed_parts,
        })
    }

    pub fn record_upload_part(
        &self,
        vault_id: VaultId,
        upload_id: &str,
        blob_id: &str,
        part_no: u32,
        byte_length: u64,
        part_hash: &str,
    ) -> Result<(), ServerError> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String, String)> = tx
            .query_row(
                "SELECT vault_id, blob_id, status FROM upload_sessions WHERE upload_id = ?1",
                params![upload_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((vid_str, sess_blob_id, status)) = row else {
            return Err(ServerError::NotFound(format!(
                "upload session `{upload_id}` not found"
            )));
        };
        if vid_str != vault_id.to_string() {
            return Err(ServerError::Forbidden(
                "upload session belongs to another vault".to_string(),
            ));
        }
        if sess_blob_id != blob_id {
            return Err(ServerError::BadRequest(
                "upload part blob_id does not match session".to_string(),
            ));
        }
        if status != "open" {
            return Err(ServerError::BadRequest(format!(
                "upload session is not open (status={status})"
            )));
        }

        if let Some(existing_hash) = tx
            .query_row(
                "SELECT part_hash FROM upload_parts WHERE upload_id = ?1 AND part_no = ?2",
                params![upload_id, i64::from(part_no)],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        {
            if existing_hash == part_hash {
                tx.commit()?;
                return Ok(());
            }
            return Err(ServerError::PartConflict(format!(
                "part {part_no} already committed with different hash"
            )));
        }

        tx.execute(
            "INSERT INTO upload_parts (upload_id, part_no, byte_length, part_hash)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                upload_id,
                i64::from(part_no),
                i64::try_from(byte_length).unwrap_or(i64::MAX),
                part_hash
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_upload_status(
        &self,
        vault_id: VaultId,
        upload_id: &str,
        status: &str,
    ) -> Result<(), ServerError> {
        let conn = self.lock_conn()?;
        let updated = conn.execute(
            "UPDATE upload_sessions SET status = ?1 WHERE upload_id = ?2 AND vault_id = ?3",
            params![status, upload_id, vault_id.to_string()],
        )?;
        if updated == 0 {
            return Err(ServerError::NotFound(format!(
                "upload session `{upload_id}` not found"
            )));
        }
        Ok(())
    }

    // ── Sync Protocol v1: Bootstrap, Changes, Atomic Commit ──────────────────

    pub fn bootstrap_page(
        &self,
        vault_id: VaultId,
        page_token: Option<&str>,
        limit: Option<usize>,
    ) -> Result<BootstrapResponse, ServerError> {
        let page_limit = limit.unwrap_or(DEFAULT_PAGE_LIMIT).clamp(1, MAX_PAGE_LIMIT);
        let conn = self.lock_conn()?;
        let vault = query_vault_tx(&conn, vault_id)?;

        let (watermark, last_source_id) = if let Some(tok) = page_token {
            let parsed = self.verify_page_token(tok)?;
            if parsed.vault_id != vault_id {
                return Err(ServerError::BadRequest(
                    "page_token belongs to another vault".to_string(),
                ));
            }
            if parsed.vault_epoch != vault.vault_epoch {
                return Err(ServerError::Conflict(Box::new(ConflictResponse {
                    code: ConflictCode::EpochChanged,
                    vault_epoch: vault.vault_epoch,
                    current: None,
                    path_occupant: None,
                    message: Some("vault epoch changed during bootstrap".to_string()),
                })));
            }
            (parsed.watermark_cursor, Some(parsed.last_source_id))
        } else {
            (vault.latest_cursor, None)
        };

        let mut stmt = if last_source_id.is_some() {
            conn.prepare(
                "SELECT source_id, head_version, path, path_fold_key, mime_hint, blob_id, byte_length
                 FROM vault_objects
                 WHERE vault_id = ?1 AND is_deleted = 0 AND last_change_cursor <= ?2 AND source_id > ?3
                 ORDER BY source_id ASC
                 LIMIT ?4",
            )?
        } else {
            conn.prepare(
                "SELECT source_id, head_version, path, path_fold_key, mime_hint, blob_id, byte_length
                 FROM vault_objects
                 WHERE vault_id = ?1 AND is_deleted = 0 AND last_change_cursor <= ?2
                 ORDER BY source_id ASC
                 LIMIT ?3",
            )?
        };

        let fetch_limit = i64::try_from(page_limit + 1).unwrap_or(201);
        let wm_i64 = i64::try_from(watermark).unwrap_or(i64::MAX);
        let vid_str = vault_id.to_string();

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<_> {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<i64>>(6)?,
            ))
        };

        let mut raw_rows = Vec::new();
        if let Some(after_sid) = last_source_id {
            let iter = stmt.query_map(
                params![&vid_str, wm_i64, after_sid.to_string(), fetch_limit],
                map_row,
            )?;
            for item in iter {
                raw_rows.push(item?);
            }
        } else {
            let iter = stmt.query_map(params![&vid_str, wm_i64, fetch_limit], map_row)?;
            for item in iter {
                raw_rows.push(item?);
            }
        }

        let has_more = raw_rows.len() > page_limit;
        if has_more {
            raw_rows.truncate(page_limit);
        }

        let mut objects = Vec::with_capacity(raw_rows.len());
        for (sid, head_ver, path, fold, mime_hint, blob_id, byte_len) in raw_rows {
            let source_id = parse_source_id(&sid)?;
            let path = path.unwrap_or_default();
            let path_fold_key = fold.unwrap_or_else(|| compute_path_fold_key(&path));
            objects.push(BootstrapObject {
                source_id,
                head_version: u64::try_from(head_ver).unwrap_or(0),
                path,
                path_fold_key,
                mime_hint,
                blob_id: blob_id.unwrap_or_default(),
                byte_length: byte_len.and_then(|v| u64::try_from(v).ok()).unwrap_or(0),
                inline_content_base64: None,
            });
        }

        let next_page_token = if has_more {
            let last_sid = objects.last().map(|o| o.source_id).ok_or_else(|| {
                ServerError::Internal("bootstrap page unexpectedly empty".to_string())
            })?;
            Some(self.sign_page_token(&PageTokenPayload {
                vault_id,
                vault_epoch: vault.vault_epoch.clone(),
                watermark_cursor: watermark,
                last_source_id: last_sid,
            })?)
        } else {
            None
        };

        Ok(BootstrapResponse {
            vault_id,
            vault_epoch: vault.vault_epoch,
            enc_mode: vault.enc_mode,
            watermark_cursor: watermark,
            objects,
            next_page_token,
        })
    }

    pub fn list_changes(
        &self,
        vault_id: VaultId,
        query: &ChangesQuery,
    ) -> Result<ChangesResponse, ServerError> {
        let page_limit = query
            .limit
            .unwrap_or(DEFAULT_PAGE_LIMIT)
            .clamp(1, MAX_PAGE_LIMIT);
        let conn = self.lock_conn()?;
        let vault = query_vault_tx(&conn, vault_id)?;

        if let Some(expected_epoch) = &query.expected_epoch
            && expected_epoch != &vault.vault_epoch
        {
            return Err(ServerError::Conflict(Box::new(ConflictResponse {
                code: ConflictCode::EpochChanged,
                vault_epoch: vault.vault_epoch,
                current: None,
                path_occupant: None,
                message: Some("vault epoch changed; re-bootstrap required".to_string()),
            })));
        }

        if query.after < vault.min_retained_cursor {
            return Err(ServerError::ResyncRequired(format!(
                "cursor {} is older than min_retained_cursor {}",
                query.after, vault.min_retained_cursor
            )));
        }

        let after_i64 = i64::try_from(query.after).unwrap_or(i64::MAX);
        let until_i64 = query
            .until
            .map(|u| i64::try_from(u).unwrap_or(i64::MAX))
            .unwrap_or(i64::MAX);
        let fetch_limit = i64::try_from(page_limit + 1).unwrap_or(201);

        let mut stmt = conn.prepare(
            "SELECT cursor, op_id, source_id, head_version, kind, path, path_fold_key, blob_id, byte_length
             FROM sync_changes
             WHERE vault_id = ?1 AND cursor > ?2 AND cursor <= ?3
             ORDER BY cursor ASC
             LIMIT ?4",
        )?;

        let rows = stmt.query_map(
            params![vault_id.to_string(), after_i64, until_i64, fetch_limit],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<i64>>(8)?,
                ))
            },
        )?;

        let mut raw_rows = Vec::new();
        for item in rows {
            raw_rows.push(item?);
        }

        let has_more = raw_rows.len() > page_limit;
        if has_more {
            raw_rows.truncate(page_limit);
        }

        let mut changes = Vec::with_capacity(raw_rows.len());
        let mut next_cursor = query.after;
        for (cursor, op_id, sid, head_ver, kind, path, fold, blob_id, byte_len) in raw_rows {
            let cursor_u64 = u64::try_from(cursor).unwrap_or(0);
            next_cursor = next_cursor.max(cursor_u64);
            let kind_enum = ChangeKind::parse(&kind)
                .ok_or_else(|| ServerError::Internal(format!("corrupt change kind `{kind}`")))?;
            changes.push(SyncChange {
                cursor: cursor_u64,
                op_id: parse_op_id(&op_id)?,
                source_id: parse_source_id(&sid)?,
                head_version: u64::try_from(head_ver).unwrap_or(0),
                kind: kind_enum,
                path,
                path_fold_key: fold,
                mime_hint: None,
                blob_id,
                byte_length: byte_len.and_then(|v| u64::try_from(v).ok()),
                inline_content_base64: None,
            });
        }

        Ok(ChangesResponse {
            vault_id,
            vault_epoch: vault.vault_epoch,
            changes,
            next_cursor,
            has_more,
            latest_cursor: vault.latest_cursor,
        })
    }

    /// Atomic conditional commit implementing `CLOUD_SYNC_SPEC.md` §3.4 (SQLite `BEGIN IMMEDIATE`
    /// with D1 `batch()` semantic parity).
    pub fn commit_object(
        &self,
        vault_id: VaultId,
        req: &CommitRequest,
    ) -> Result<(CommitReceipt, bool), ServerError> {
        let now = now_unix_ms();
        let req_hash = compute_commit_request_hash(req);
        let vid = vault_id.to_string();
        let sid = req.source_id.to_string();
        let op_id_str = req.op_id.to_string();

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let vault = query_vault_tx(&tx, vault_id)?;
        if req.vault_epoch != vault.vault_epoch {
            return Err(ServerError::Conflict(Box::new(ConflictResponse {
                code: ConflictCode::EpochChanged,
                vault_epoch: vault.vault_epoch,
                current: None,
                path_occupant: None,
                message: Some("vault_epoch mismatch".to_string()),
            })));
        }

        // 1. Idempotency replay check `(vault_id, vault_epoch, op_id)`.
        if let Some((stored_hash, rec_sid, rec_head, rec_cursor)) = tx
            .query_row(
                "SELECT request_hash, source_id, head_version, cursor
                 FROM commit_receipts
                 WHERE vault_id = ?1 AND vault_epoch = ?2 AND op_id = ?3",
                params![&vid, &vault.vault_epoch, &op_id_str],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?
        {
            if stored_hash == req_hash {
                let receipt = CommitReceipt {
                    vault_epoch: vault.vault_epoch,
                    op_id: req.op_id,
                    source_id: parse_source_id(&rec_sid)?,
                    head_version: u64::try_from(rec_head).unwrap_or(0),
                    cursor: u64::try_from(rec_cursor).unwrap_or(0),
                };
                tx.commit()?;
                return Ok((receipt, false));
            }
            return Err(ServerError::Conflict(Box::new(ConflictResponse {
                code: ConflictCode::OpIdConflict,
                vault_epoch: vault.vault_epoch,
                current: query_object_snapshot_tx(&tx, vault_id, req.source_id)?,
                path_occupant: None,
                message: Some("op_id already used with different commit parameters".to_string()),
            })));
        }

        // 2. Validate `Put` payload & verify blob is active in this vault (clearing any GC mark).
        let (clean_path, fold_key, blob_id, byte_length) = match req.kind {
            ChangeKind::Put => {
                let path = req
                    .path
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| {
                        ServerError::BadRequest("put commit requires path".to_string())
                    })?;
                validate_sync_relative_path(path)?;
                let fold = req
                    .path_fold_key
                    .clone()
                    .unwrap_or_else(|| compute_path_fold_key(path));
                let bid = req.blob_id.as_deref().ok_or_else(|| {
                    ServerError::BadRequest("put commit requires blob_id".to_string())
                })?;
                let blob_len: Option<i64> = tx
                    .query_row(
                        "SELECT byte_length FROM vault_blobs
                         WHERE vault_id = ?1 AND blob_id = ?2 AND state = 'active'",
                        params![&vid, bid],
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(stored_len) = blob_len else {
                    return Err(ServerError::BadRequest(format!(
                        "blob `{bid}` is not uploaded/completed in vault {vault_id}"
                    )));
                };
                // Race defense against two-phase GC: clear any pending GC mark inside commit tx!
                tx.execute(
                    "UPDATE vault_blobs SET gc_marked_at_ms = NULL
                     WHERE vault_id = ?1 AND blob_id = ?2",
                    params![&vid, bid],
                )?;
                let effective_len = req
                    .byte_length
                    .unwrap_or_else(|| u64::try_from(stored_len).unwrap_or(0));
                (
                    Some(path.to_string()),
                    Some(fold),
                    Some(bid.to_string()),
                    Some(effective_len),
                )
            }
            ChangeKind::Delete => (None, None, None, None),
        };

        // 3. Optimistic concurrency check on `expected_head_version`.
        let existing_snap = query_object_snapshot_tx(&tx, vault_id, req.source_id)?;
        match (&existing_snap, req.expected_head_version) {
            (None, 0) => {}
            (Some(curr), exp) if curr.head_version == exp => {}
            _ => {
                return Err(ServerError::Conflict(Box::new(ConflictResponse {
                    code: ConflictCode::HeadConflict,
                    vault_epoch: vault.vault_epoch,
                    current: existing_snap,
                    path_occupant: None,
                    message: Some("expected_head_version mismatch".to_string()),
                })));
            }
        }

        // 4. Active `path_fold_key` uniqueness check against distinct `source_id`.
        if let Some(ref fold) = fold_key
            && let Some(occupant) =
                query_active_path_occupant_tx(&tx, vault_id, fold, req.source_id)?
        {
            return Err(ServerError::Conflict(Box::new(ConflictResponse {
                code: ConflictCode::PathConflict,
                vault_epoch: vault.vault_epoch,
                current: existing_snap,
                path_occupant: Some(occupant),
                message: Some(
                    "target path_fold_key is already occupied by another active object".to_string(),
                ),
            })));
        }

        // 5. Monotonically advance Vault `latest_cursor` and update object/changelog/receipt atomically.
        let new_head_version = req.expected_head_version.saturating_add(1);
        let new_cursor = vault.latest_cursor.saturating_add(1);
        let new_cursor_i64 = i64::try_from(new_cursor).unwrap_or(i64::MAX);
        let new_head_i64 = i64::try_from(new_head_version).unwrap_or(i64::MAX);

        tx.execute(
            "UPDATE vaults SET latest_cursor = ?1 WHERE vault_id = ?2",
            params![new_cursor_i64, &vid],
        )?;

        if existing_snap.is_none() {
            tx.execute(
                "INSERT INTO vault_objects (
                    vault_id, source_id, head_version, is_deleted, path, path_fold_key,
                    mime_hint, blob_id, byte_length, last_change_cursor, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    &vid,
                    &sid,
                    new_head_i64,
                    i64::from(req.kind == ChangeKind::Delete),
                    clean_path.as_deref(),
                    fold_key.as_deref(),
                    req.mime_hint.as_deref(),
                    blob_id.as_deref(),
                    byte_length.map(|v| i64::try_from(v).unwrap_or(i64::MAX)),
                    new_cursor_i64,
                    now,
                ],
            )?;
        } else {
            let changed = tx.execute(
                "UPDATE vault_objects
                 SET head_version = ?1, is_deleted = ?2, path = ?3, path_fold_key = ?4,
                     mime_hint = ?5, blob_id = ?6, byte_length = ?7,
                     last_change_cursor = ?8, updated_at_ms = ?9
                 WHERE vault_id = ?10 AND source_id = ?11 AND head_version = ?12",
                params![
                    new_head_i64,
                    i64::from(req.kind == ChangeKind::Delete),
                    clean_path.as_deref(),
                    fold_key.as_deref(),
                    req.mime_hint.as_deref(),
                    blob_id.as_deref(),
                    byte_length.map(|v| i64::try_from(v).unwrap_or(i64::MAX)),
                    new_cursor_i64,
                    now,
                    &vid,
                    &sid,
                    i64::try_from(req.expected_head_version).unwrap_or(i64::MAX),
                ],
            )?;
            if changed != 1 {
                return Err(ServerError::Conflict(Box::new(ConflictResponse {
                    code: ConflictCode::HeadConflict,
                    vault_epoch: vault.vault_epoch,
                    current: query_object_snapshot_tx(&tx, vault_id, req.source_id)?,
                    path_occupant: None,
                    message: Some("concurrent update detected during commit".to_string()),
                })));
            }
        }

        tx.execute(
            "INSERT INTO sync_changes (
                vault_id, cursor, vault_epoch, op_id, source_id, head_version,
                kind, path, path_fold_key, blob_id, byte_length, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                &vid,
                new_cursor_i64,
                &vault.vault_epoch,
                &op_id_str,
                &sid,
                new_head_i64,
                req.kind.as_str(),
                clean_path.as_deref(),
                fold_key.as_deref(),
                blob_id.as_deref(),
                byte_length.map(|v| i64::try_from(v).unwrap_or(i64::MAX)),
                now,
            ],
        )?;

        tx.execute(
            "INSERT INTO commit_receipts (
                vault_id, vault_epoch, op_id, request_hash, source_id, head_version, cursor, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                &vid,
                &vault.vault_epoch,
                &op_id_str,
                &req_hash,
                &sid,
                new_head_i64,
                new_cursor_i64,
                now,
            ],
        )?;

        tx.commit()?;
        Ok((
            CommitReceipt {
                vault_epoch: vault.vault_epoch,
                op_id: req.op_id,
                source_id: req.source_id,
                head_version: new_head_version,
                cursor: new_cursor,
            },
            true,
        ))
    }

    // ── Two-Phase Safe GC (§4.3) ─────────────────────────────────────────────

    /// Phase 1 (Mark) + optional Phase 2 (Sweep after grace window).
    ///
    /// Reachable roots:
    /// - Active `vault_objects` (`is_deleted = 0`)
    /// - Retained `sync_changes` (`cursor >= vaults.min_retained_cursor`)
    /// - Open unexpired `upload_sessions`
    pub fn run_two_phase_gc(
        &self,
        grace_secs: u64,
        mark_only: bool,
    ) -> Result<GcReport, ServerError> {
        let now = now_unix_ms();
        let grace_ms = (grace_secs as i64).saturating_mul(1000);
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Unmark any blob that became reachable again.
        let unmarked = tx.execute(
            "UPDATE vault_blobs
             SET gc_marked_at_ms = NULL
             WHERE state = 'active' AND gc_marked_at_ms IS NOT NULL
               AND (
                 EXISTS (
                     SELECT 1 FROM vault_objects o
                     WHERE o.vault_id = vault_blobs.vault_id
                       AND o.blob_id = vault_blobs.blob_id
                       AND o.is_deleted = 0
                 )
                 OR EXISTS (
                     SELECT 1 FROM sync_changes c
                     JOIN vaults v ON v.vault_id = c.vault_id
                     WHERE c.vault_id = vault_blobs.vault_id
                       AND c.blob_id = vault_blobs.blob_id
                       AND c.cursor >= v.min_retained_cursor
                 )
                 OR EXISTS (
                     SELECT 1 FROM upload_sessions u
                     WHERE u.vault_id = vault_blobs.vault_id
                       AND u.blob_id = vault_blobs.blob_id
                       AND u.status = 'open'
                       AND u.expires_at_ms > ?1
                 )
               )",
            params![now],
        )?;

        // Mark currently unreachable active blobs that are not yet marked.
        let marked = tx.execute(
            "UPDATE vault_blobs
             SET gc_marked_at_ms = ?1
             WHERE state = 'active' AND gc_marked_at_ms IS NULL
               AND NOT EXISTS (
                   SELECT 1 FROM vault_objects o
                   WHERE o.vault_id = vault_blobs.vault_id
                     AND o.blob_id = vault_blobs.blob_id
                     AND o.is_deleted = 0
               )
               AND NOT EXISTS (
                   SELECT 1 FROM sync_changes c
                   JOIN vaults v ON v.vault_id = c.vault_id
                   WHERE c.vault_id = vault_blobs.vault_id
                     AND c.blob_id = vault_blobs.blob_id
                     AND c.cursor >= v.min_retained_cursor
               )
               AND NOT EXISTS (
                   SELECT 1 FROM upload_sessions u
                   WHERE u.vault_id = vault_blobs.vault_id
                     AND u.blob_id = vault_blobs.blob_id
                     AND u.status = 'open'
                     AND u.expires_at_ms > ?1
               )",
            params![now],
        )?;

        let mut quarantined_blobs = Vec::new();
        if !mark_only {
            let cutoff = now.saturating_sub(grace_ms);
            let candidates: Vec<(String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT vault_id, blob_id FROM vault_blobs
                     WHERE state = 'active'
                       AND gc_marked_at_ms IS NOT NULL
                       AND gc_marked_at_ms <= ?1
                       AND NOT EXISTS (
                           SELECT 1 FROM vault_objects o
                           WHERE o.vault_id = vault_blobs.vault_id
                             AND o.blob_id = vault_blobs.blob_id
                             AND o.is_deleted = 0
                       )
                       AND NOT EXISTS (
                           SELECT 1 FROM sync_changes c
                           JOIN vaults v ON v.vault_id = c.vault_id
                           WHERE c.vault_id = vault_blobs.vault_id
                             AND c.blob_id = vault_blobs.blob_id
                             AND c.cursor >= v.min_retained_cursor
                       )
                       AND NOT EXISTS (
                           SELECT 1 FROM upload_sessions u
                           WHERE u.vault_id = vault_blobs.vault_id
                             AND u.blob_id = vault_blobs.blob_id
                             AND u.status = 'open'
                             AND u.expires_at_ms > ?2
                       )",
                )?;
                let rows = stmt.query_map(params![cutoff, now], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                let mut v = Vec::new();
                for item in rows {
                    v.push(item?);
                }
                v
            };

            for (vid_str, bid) in candidates {
                tx.execute(
                    "UPDATE vault_blobs SET state = 'quarantined'
                     WHERE vault_id = ?1 AND blob_id = ?2",
                    params![&vid_str, &bid],
                )?;
                quarantined_blobs.push((parse_vault_id(&vid_str)?, bid));
            }
        }

        tx.commit()?;
        Ok(GcReport {
            marked_count: marked,
            unmarked_count: unmarked,
            quarantined_blobs,
        })
    }

    // ── Backup/Restore Queries ───────────────────────────────────────────────

    pub fn list_all_active_blobs(&self) -> Result<Vec<(VaultId, String)>, ServerError> {
        let conn = self.lock_conn()?;
        let mut stmt =
            conn.prepare("SELECT vault_id, blob_id FROM vault_blobs WHERE state = 'active'")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for item in rows {
            let (vid, bid) = item?;
            out.push((parse_vault_id(&vid)?, bid));
        }
        Ok(out)
    }

    pub fn list_all_active_object_blobs(
        &self,
    ) -> Result<Vec<(VaultId, String, String)>, ServerError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT o.vault_id, o.blob_id, v.enc_mode
             FROM vault_objects o
             JOIN vaults v ON v.vault_id = o.vault_id
             WHERE o.is_deleted = 0 AND o.blob_id IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in rows {
            let (vid, bid, enc_mode) = item?;
            out.push((parse_vault_id(&vid)?, bid, enc_mode));
        }
        Ok(out)
    }
}

fn query_vault_tx(conn: &Connection, vault_id: VaultId) -> Result<VaultInfo, ServerError> {
    let row = conn
        .query_row(
            "SELECT display_name, vault_epoch, enc_mode, latest_cursor, min_retained_cursor, created_at_ms
             FROM vaults
             WHERE vault_id = ?1",
            params![vault_id.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((
        display_name,
        vault_epoch,
        enc_mode,
        latest_cursor,
        min_retained_cursor,
        created_at_ms,
    )) = row
    else {
        return Err(ServerError::NotFound(format!("vault {vault_id} not found")));
    };
    Ok(VaultInfo {
        vault_id,
        display_name,
        vault_epoch,
        enc_mode,
        latest_cursor: u64::try_from(latest_cursor).unwrap_or(0),
        min_retained_cursor: u64::try_from(min_retained_cursor).unwrap_or(0),
        created_at_ms,
    })
}

fn query_object_snapshot_tx(
    conn: &Connection,
    vault_id: VaultId,
    source_id: SourceId,
) -> Result<Option<ConflictObjectSnapshot>, ServerError> {
    let row = conn
        .query_row(
            "SELECT head_version, is_deleted, path, path_fold_key, blob_id, byte_length
             FROM vault_objects
             WHERE vault_id = ?1 AND source_id = ?2",
            params![vault_id.to_string(), source_id.to_string()],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((head_ver, is_deleted, path, path_fold_key, blob_id, byte_length)) = row else {
        return Ok(None);
    };
    Ok(Some(ConflictObjectSnapshot {
        source_id,
        head_version: u64::try_from(head_ver).unwrap_or(0),
        kind: if is_deleted != 0 {
            ChangeKind::Delete
        } else {
            ChangeKind::Put
        },
        path,
        path_fold_key,
        blob_id,
        byte_length: byte_length.and_then(|v| u64::try_from(v).ok()),
    }))
}

fn query_active_path_occupant_tx(
    conn: &Connection,
    vault_id: VaultId,
    path_fold_key: &str,
    excluding_source_id: SourceId,
) -> Result<Option<ConflictObjectSnapshot>, ServerError> {
    let row = conn
        .query_row(
            "SELECT source_id, head_version, path, path_fold_key, blob_id, byte_length
             FROM vault_objects
             WHERE vault_id = ?1 AND path_fold_key = ?2 AND is_deleted = 0 AND source_id != ?3",
            params![
                vault_id.to_string(),
                path_fold_key,
                excluding_source_id.to_string()
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((sid, head_ver, path, fold, blob_id, byte_length)) = row else {
        return Ok(None);
    };
    Ok(Some(ConflictObjectSnapshot {
        source_id: parse_source_id(&sid)?,
        head_version: u64::try_from(head_ver).unwrap_or(0),
        kind: ChangeKind::Put,
        path,
        path_fold_key: fold,
        blob_id,
        byte_length: byte_length.and_then(|v| u64::try_from(v).ok()),
    }))
}

fn validate_sync_relative_path(path: &str) -> Result<(), ServerError> {
    if path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.contains('\\')
        || path.contains('\0')
    {
        return Err(ServerError::BadRequest(format!("invalid path `{path}`")));
    }
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg == ".weftleaf" || seg == ".git" {
            return Err(ServerError::BadRequest(format!(
                "disallowed path segment in `{path}`"
            )));
        }
    }
    Ok(())
}

fn configure_connection(conn: &Connection) -> Result<(), ServerError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;
    Ok(())
}

fn run_migrations(conn: &Connection) -> Result<(), ServerError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at_ms INTEGER NOT NULL
        );",
    )?;
    let current: u32 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?;
    if current > SERVER_SCHEMA_VERSION {
        return Err(ServerError::Internal(format!(
            "server.sqlite schema version {current} is newer than supported {SERVER_SCHEMA_VERSION}"
        )));
    }
    if current < 1 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE server_meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE vaults (
                vault_id TEXT PRIMARY KEY,
                display_name TEXT NOT NULL,
                vault_epoch TEXT NOT NULL,
                enc_mode TEXT NOT NULL DEFAULT 'plain_v1',
                latest_cursor INTEGER NOT NULL DEFAULT 0,
                min_retained_cursor INTEGER NOT NULL DEFAULT 0,
                created_at_ms INTEGER NOT NULL
            );

            CREATE TABLE devices (
                device_id TEXT PRIMARY KEY,
                device_name TEXT NOT NULL,
                token_hash TEXT NOT NULL UNIQUE,
                scopes_json TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                revoked_at_ms INTEGER
            );

            CREATE TABLE pairing_codes (
                code_hash TEXT PRIMARY KEY,
                vault_scopes_json TEXT NOT NULL,
                expires_at_ms INTEGER NOT NULL,
                used_at_ms INTEGER
            );

            CREATE TABLE vault_objects (
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                source_id TEXT NOT NULL,
                head_version INTEGER NOT NULL,
                is_deleted INTEGER NOT NULL,
                path TEXT,
                path_fold_key TEXT,
                mime_hint TEXT,
                blob_id TEXT,
                byte_length INTEGER,
                last_change_cursor INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY (vault_id, source_id)
            );

            CREATE UNIQUE INDEX idx_vault_objects_active_fold
                ON vault_objects(vault_id, path_fold_key)
                WHERE is_deleted = 0;

            CREATE INDEX idx_vault_objects_bootstrap
                ON vault_objects(vault_id, is_deleted, last_change_cursor, source_id);

            CREATE TABLE sync_changes (
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                cursor INTEGER NOT NULL,
                vault_epoch TEXT NOT NULL,
                op_id TEXT NOT NULL,
                source_id TEXT NOT NULL,
                head_version INTEGER NOT NULL,
                kind TEXT NOT NULL,
                path TEXT,
                path_fold_key TEXT,
                blob_id TEXT,
                byte_length INTEGER,
                created_at_ms INTEGER NOT NULL,
                PRIMARY KEY (vault_id, cursor)
            );

            CREATE TABLE commit_receipts (
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                vault_epoch TEXT NOT NULL,
                op_id TEXT NOT NULL,
                request_hash TEXT NOT NULL,
                source_id TEXT NOT NULL,
                head_version INTEGER NOT NULL,
                cursor INTEGER NOT NULL,
                created_at_ms INTEGER NOT NULL,
                PRIMARY KEY (vault_id, vault_epoch, op_id)
            );

            CREATE TABLE vault_blobs (
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                blob_id TEXT NOT NULL,
                byte_length INTEGER NOT NULL,
                state TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                gc_marked_at_ms INTEGER,
                PRIMARY KEY (vault_id, blob_id)
            );

            CREATE TABLE upload_sessions (
                upload_id TEXT PRIMARY KEY,
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                blob_id TEXT NOT NULL,
                expected_size INTEGER NOT NULL,
                part_size INTEGER NOT NULL,
                expires_at_ms INTEGER NOT NULL,
                status TEXT NOT NULL
            );

            CREATE TABLE upload_parts (
                upload_id TEXT NOT NULL REFERENCES upload_sessions(upload_id),
                part_no INTEGER NOT NULL,
                byte_length INTEGER NOT NULL,
                part_hash TEXT NOT NULL,
                PRIMARY KEY (upload_id, part_no)
            );",
        )?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (1, ?1)",
            params![now_unix_ms()],
        )?;
        tx.commit()?;
    }
    Ok(())
}

fn ensure_server_id(conn: &Connection) -> Result<String, ServerError> {
    if let Some(existing) = conn
        .query_row(
            "SELECT value FROM server_meta WHERE key = 'server_id'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    {
        return Ok(existing);
    }
    let id = format!("srv_{}", Uuid::new_v4());
    conn.execute(
        "INSERT INTO server_meta (key, value) VALUES ('server_id', ?1)",
        params![&id],
    )?;
    Ok(id)
}

fn load_or_create_server_key(path: &Path) -> Result<[u8; 32], ServerError> {
    if path.is_file() {
        let bytes = fs::read(path)?;
        if bytes.len() == 32 {
            let mut key = [0u8; 32];
            key.copy_from_slice(&bytes);
            return Ok(key);
        }
    }
    let mut key = [0u8; 32];
    let a = *Uuid::new_v4().as_bytes();
    let b = *Uuid::new_v4().as_bytes();
    key[..16].copy_from_slice(&a);
    key[16..].copy_from_slice(&b);
    fs::write(path, key)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(key)
}

fn generate_epoch() -> String {
    format!("ep_{}", Uuid::new_v4().simple())
}

fn parse_vault_id(s: &str) -> Result<VaultId, ServerError> {
    VaultId::from_str(s).map_err(|err| ServerError::Internal(format!("invalid vault_id: {err}")))
}

fn parse_source_id(s: &str) -> Result<SourceId, ServerError> {
    SourceId::from_str(s).map_err(|err| ServerError::Internal(format!("invalid source_id: {err}")))
}

fn parse_op_id(s: &str) -> Result<OperationId, ServerError> {
    OperationId::from_str(s).map_err(|err| ServerError::Internal(format!("invalid op_id: {err}")))
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

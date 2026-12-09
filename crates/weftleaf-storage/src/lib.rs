pub mod backup_archive;
pub mod config_store;
pub mod index_db;
pub mod indexer;
pub mod memory_db;
pub mod memory_store;
pub mod path_security;
pub mod quick_note;
pub mod safe_replace;
pub mod state_db;
pub mod storage;
pub mod sync_db;
pub mod vault_scanner;
#[cfg(feature = "watcher")]
pub mod watcher;
pub mod webdav_backup_db;

pub use backup_archive::{
    BACKUP_MANIFEST_ENTRY, BackupArchiveManifest, ExportBackupParams, RestoreArchiveOutcome,
    build_backup_filename, export_vault_backup_zip, restore_backup_as_new_vault,
    restore_backup_into_existing_vault,
};
pub use index_db::{INDEX_PARSER_VERSION, INDEX_SCHEMA_VERSION, IndexDb};
pub use indexer::LocalVaultIndex;
pub use memory_store::LocalMemoryService;
pub use quick_note::{execute_capture_quick_note, list_inbox_notes};
pub use state_db::STATE_SCHEMA_VERSION;
pub use storage::{
    AttachmentGovernanceQuery, LocalVaultStorage, RemoteAttachmentSnapshot, RemoteEchoSuppressor,
};
pub use sync_db::{SyncBindingRecord, SyncObjectRecord, SyncOutboxRecord, SyncTransferRecord};
pub use vault_scanner::{
    ScannedVaultFile, VaultFileKind, VaultScanReport, VaultScanScope, classify_vault_file_kind,
    scan_vault_files, verify_vault_mount_marker,
};
#[cfg(feature = "watcher")]
pub use watcher::{VaultWatchHint, VaultWatcherManager};
pub use webdav_backup_db::{BackupConfigRecord, WebDavSyncBindingRecord, WebDavSyncEntryRecord};

pub mod config_store;
pub mod index_db;
pub mod indexer;
pub mod memory_db;
pub mod memory_store;
pub mod path_security;
pub mod state_db;
pub mod storage;
pub mod watcher;
pub mod win_replace;

pub use index_db::{INDEX_PARSER_VERSION, INDEX_SCHEMA_VERSION, IndexDb};
pub use indexer::LocalVaultIndex;
pub use memory_store::LocalMemoryService;
pub use state_db::STATE_SCHEMA_VERSION;
pub use storage::LocalVaultStorage;
pub use watcher::{VaultWatchHint, VaultWatcherManager};

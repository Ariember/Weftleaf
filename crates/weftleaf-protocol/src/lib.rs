pub mod client;
pub mod endpoint;
pub mod framing;
pub mod messages;
#[cfg(windows)]
pub mod win_ipc;

pub const PROTOCOL_MAJOR_VERSION: u32 = 1;
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

pub use client::{
    ConnectedClient, IpcClient, ensure_daemon, ensure_daemon_with_binding, try_connect_existing,
    try_connect_existing_with_binding,
};
pub use endpoint::ProfilePaths;
pub use framing::{read_frame, write_frame};
pub use messages::{
    CAPABILITY_ATTACHMENTS, CAPABILITY_CONFIG, CAPABILITY_CONNECTION_AUTH, CAPABILITY_DIAGNOSTICS,
    CAPABILITY_DOCUMENT_MANAGE, CAPABILITY_DOCUMENTS, CAPABILITY_FILE_PREVIEW, CAPABILITY_GRAPH,
    CAPABILITY_HEALTH, CAPABILITY_IMPORT, CAPABILITY_INDEX, CAPABILITY_LINKS, CAPABILITY_MEMORY,
    CAPABILITY_MEMORY_GOVERNANCE, CAPABILITY_RECOVERY, CAPABILITY_SEARCH, CAPABILITY_STATUS,
    CAPABILITY_TRAY_LIFECYCLE, CAPABILITY_UNIFIED_MEMORY_STORAGE, CAPABILITY_VAULT,
    CAPABILITY_VAULT_MANAGE, CAPABILITY_WATCHER, ClientKind, DAEMON_CAPABILITIES, Envelope,
    HandshakeRequest, HandshakeResponse, MessagePayload, ServiceRequest, ServiceResponse,
};

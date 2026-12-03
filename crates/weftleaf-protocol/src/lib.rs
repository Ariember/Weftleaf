pub mod client;
pub mod endpoint;
pub mod framing;
pub mod messages;
#[cfg(windows)]
pub mod win_ipc;

pub const PROTOCOL_MAJOR_VERSION: u32 = 1;
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

pub use client::{ConnectedClient, IpcClient, ensure_daemon, try_connect_existing};
pub use endpoint::ProfilePaths;
pub use framing::{read_frame, write_frame};
pub use messages::{
    ClientKind, Envelope, HandshakeRequest, HandshakeResponse, MessagePayload, ServiceRequest,
    ServiceResponse,
};

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};
use weftleaf_core::{CoreError, DaemonStatus, ErrorCode};
use weftleaf_protocol::{
    ClientKind, ConnectedClient, HandshakeResponse, ProfilePaths, ensure_daemon,
};

/// Result of querying the single-instance daemon over local IPC.
#[derive(Debug, Clone)]
pub struct DaemonSnapshot {
    pub request_seq: u64,
    pub handshake: Option<HandshakeResponse>,
    pub status: Option<DaemonStatus>,
    pub error: Option<CoreError>,
}

enum ClientCommand {
    FetchStatus {
        request_seq: u64,
        reply: oneshot::Sender<DaemonSnapshot>,
    },
    Shutdown,
}

/// Dedicated background IPC worker that keeps a live named-pipe connection to `weftleafd`
/// off the GPUI UI thread and releases it cleanly when dropped.
#[derive(Clone)]
pub struct ServiceClientHandle {
    tx: mpsc::Sender<ClientCommand>,
    profile_display: Arc<String>,
    pipe_name: Arc<String>,
}

impl ServiceClientHandle {
    pub fn spawn(profile: ProfilePaths) -> Result<Self, CoreError> {
        let (tx, mut rx) = mpsc::channel::<ClientCommand>(32);
        let profile_display = Arc::new(profile.profile_dir.to_string_lossy().into_owned());
        let pipe_name = Arc::new(profile.pipe_name.clone());

        std::thread::Builder::new()
            .name("weftleaf-desktop-ipc".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        warn!(error = %err, "failed to create desktop IPC runtime");
                        return;
                    }
                };

                runtime.block_on(async move {
                    let mut conn: Option<ConnectedClient> = None;

                    while let Some(cmd) = rx.recv().await {
                        match cmd {
                            ClientCommand::FetchStatus { request_seq, reply } => {
                                let snapshot =
                                    fetch_status_with_reconnect(&profile, &mut conn, request_seq)
                                        .await;
                                let _ = reply.send(snapshot);
                            }
                            ClientCommand::Shutdown => {
                                info!("desktop IPC worker shutting down");
                                break;
                            }
                        }
                    }

                    // Dropping `conn` closes the named pipe so the daemon decrements active_clients.
                    drop(conn);
                });
            })
            .map_err(|err| {
                CoreError::new(
                    ErrorCode::Internal,
                    format!("failed to start desktop IPC worker thread: {err}"),
                )
            })?;

        Ok(Self {
            tx,
            profile_display,
            pipe_name,
        })
    }

    pub fn profile_display(&self) -> &str {
        &self.profile_display
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    pub fn request_status(&self, request_seq: u64) -> oneshot::Receiver<DaemonSnapshot> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .try_send(ClientCommand::FetchStatus {
                request_seq,
                reply: reply_tx,
            })
            .is_err()
        {
            let (err_tx, err_rx) = oneshot::channel();
            let _ = err_tx.send(DaemonSnapshot {
                request_seq,
                handshake: None,
                status: None,
                error: Some(CoreError::new(
                    ErrorCode::Busy,
                    "IPC request queue is busy or closed",
                )),
            });
            return err_rx;
        }
        reply_rx
    }

    pub fn shutdown(&self) {
        let _ = self.tx.try_send(ClientCommand::Shutdown);
    }
}

async fn fetch_status_with_reconnect(
    profile: &ProfilePaths,
    conn: &mut Option<ConnectedClient>,
    request_seq: u64,
) -> DaemonSnapshot {
    if conn.is_none() {
        match ensure_daemon(
            profile,
            ClientKind::Desktop,
            env!("CARGO_PKG_VERSION"),
            Duration::from_secs(5),
        )
        .await
        {
            Ok(connected) => *conn = Some(connected),
            Err(err) => {
                return DaemonSnapshot {
                    request_seq,
                    handshake: None,
                    status: None,
                    error: Some(err),
                };
            }
        }
    }

    if let Some(active) = conn.as_mut() {
        match active.client.get_status().await {
            Ok(status) => {
                return DaemonSnapshot {
                    request_seq,
                    handshake: Some(active.handshake.clone()),
                    status: Some(status),
                    error: None,
                };
            }
            Err(first_err) => {
                warn!(error = %first_err, "daemon status request failed; attempting reconnect");
                *conn = None;
            }
        }
    }

    match ensure_daemon(
        profile,
        ClientKind::Desktop,
        env!("CARGO_PKG_VERSION"),
        Duration::from_secs(5),
    )
    .await
    {
        Ok(mut connected) => match connected.client.get_status().await {
            Ok(status) => {
                let handshake = connected.handshake.clone();
                *conn = Some(connected);
                DaemonSnapshot {
                    request_seq,
                    handshake: Some(handshake),
                    status: Some(status),
                    error: None,
                }
            }
            Err(err) => DaemonSnapshot {
                request_seq,
                handshake: None,
                status: None,
                error: Some(err),
            },
        },
        Err(err) => DaemonSnapshot {
            request_seq,
            handshake: None,
            status: None,
            error: Some(err),
        },
    }
}

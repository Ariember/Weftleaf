use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::time::timeout;
use tracing::{debug, warn};
use weftleaf_core::{CoreError, DaemonStatus, DiagnosticsReport, ErrorCode, HealthInfo, RequestId};

use crate::PROTOCOL_MAJOR_VERSION;
use crate::endpoint::ProfilePaths;
use crate::framing::{read_frame, write_frame};
use crate::messages::{
    ClientKind, Envelope, HandshakeRequest, HandshakeResponse, MessagePayload, ServiceRequest,
    ServiceResponse,
};

#[cfg(windows)]
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub struct ConnectedClient {
    pub client: IpcClient,
    pub handshake: HandshakeResponse,
}

pub struct IpcClient {
    #[cfg(windows)]
    pipe: NamedPipeClient,
    request_timeout: Duration,
}

impl IpcClient {
    pub fn with_timeout(mut self, timeout_dur: Duration) -> Self {
        self.request_timeout = timeout_dur;
        self
    }

    pub async fn send_request(
        &mut self,
        request: ServiceRequest,
    ) -> Result<ServiceResponse, CoreError> {
        let req_id = RequestId::new();
        let envelope = Envelope::new(req_id, MessagePayload::Request(request));
        let fut = async {
            #[cfg(windows)]
            {
                write_frame(&mut self.pipe, &envelope).await?;
                let response = read_frame(&mut self.pipe).await?.ok_or_else(|| {
                    CoreError::new(
                        ErrorCode::TransportDisconnected,
                        "daemon closed connection before replying",
                    )
                    .with_request_id(req_id)
                })?;
                if response.protocol_version != PROTOCOL_MAJOR_VERSION {
                    return Err(CoreError::new(
                        ErrorCode::ProtocolMismatch,
                        format!(
                            "protocol version mismatch: client={} daemon={}",
                            PROTOCOL_MAJOR_VERSION, response.protocol_version
                        ),
                    )
                    .with_request_id(req_id));
                }
                match response.payload {
                    MessagePayload::Response(resp) => Ok(resp),
                    MessagePayload::Error(err) => Err(err),
                    other => Err(CoreError::new(
                        ErrorCode::ProtocolMismatch,
                        format!("unexpected IPC response payload: {other:?}"),
                    )
                    .with_request_id(req_id)),
                }
            }
            #[cfg(not(windows))]
            {
                let _ = envelope;
                Err(CoreError::new(
                    ErrorCode::UnsupportedPlatform,
                    "IPC transport is currently implemented for Windows named pipes only",
                ))
            }
        };

        timeout(self.request_timeout, fut).await.map_err(|_| {
            CoreError::new(
                ErrorCode::Busy,
                format!("IPC request timed out after {:?}", self.request_timeout),
            )
            .with_request_id(req_id)
        })?
    }

    pub async fn health(&mut self) -> Result<HealthInfo, CoreError> {
        match self.send_request(ServiceRequest::Health).await? {
            ServiceResponse::Health(info) => Ok(info),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected Health response, got {other:?}"),
            )),
        }
    }

    pub async fn get_status(&mut self) -> Result<DaemonStatus, CoreError> {
        match self.send_request(ServiceRequest::GetStatus).await? {
            ServiceResponse::Status(status) => Ok(status),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected Status response, got {other:?}"),
            )),
        }
    }

    pub async fn get_diagnostics(&mut self) -> Result<DiagnosticsReport, CoreError> {
        match self.send_request(ServiceRequest::GetDiagnostics).await? {
            ServiceResponse::Diagnostics(diag) => Ok(diag),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected Diagnostics response, got {other:?}"),
            )),
        }
    }
}

/// Attempts to connect to an already-running daemon without spawning one.
pub async fn try_connect_existing(
    profile: &ProfilePaths,
    client_kind: ClientKind,
    client_version: &str,
) -> Result<Option<ConnectedClient>, CoreError> {
    #[cfg(windows)]
    {
        match open_pipe_with_busy_retry(&profile.pipe_name, Duration::from_millis(500)).await? {
            Some(pipe) => {
                let connected = perform_handshake(pipe, client_kind, client_version).await?;
                Ok(Some(connected))
            }
            None => Ok(None),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (profile, client_kind, client_version);
        Err(CoreError::new(
            ErrorCode::UnsupportedPlatform,
            "named pipe IPC is only implemented on Windows",
        ))
    }
}

/// Connects to the single-instance daemon for `profile`, starting `weftleafd` under an OS startup
/// mutex if no instance is currently running, and verifies protocol handshake + health response.
pub async fn ensure_daemon(
    profile: &ProfilePaths,
    client_kind: ClientKind,
    client_version: &str,
    startup_timeout: Duration,
) -> Result<ConnectedClient, CoreError> {
    #[cfg(not(windows))]
    {
        let _ = (profile, client_kind, client_version, startup_timeout);
        Err(CoreError::new(
            ErrorCode::UnsupportedPlatform,
            "ensure_daemon is only implemented on Windows",
        ))
    }

    #[cfg(windows)]
    {
        // Fast path: daemon is already running.
        if let Some(mut connected) =
            try_connect_existing(profile, client_kind, client_version).await?
        {
            connected.client.health().await?;
            return Ok(connected);
        }

        profile.ensure_dirs()?;

        // Serialize concurrent startup attempts across clients using an OS mutex.
        let startup_mutex_name = profile.startup_mutex_name.clone();
        let lock_timeout_ms = startup_timeout.as_millis().min(u32::MAX as u128) as u32;
        let _startup_guard =
            crate::win_ipc::AsyncNamedMutexGuard::lock(startup_mutex_name, lock_timeout_ms).await?;

        // Re-check after acquiring startup lock in case another client just started the daemon.
        if let Some(mut connected) =
            try_connect_existing(profile, client_kind, client_version).await?
        {
            connected.client.health().await?;
            return Ok(connected);
        }

        let daemon_exe = resolve_adjacent_daemon_exe()?;
        spawn_detached_daemon(&daemon_exe, &profile.profile_dir)?;

        let deadline = Instant::now() + startup_timeout;
        let mut backoff = Duration::from_millis(25);
        let mut last_err: Option<CoreError> = None;

        while Instant::now() < deadline {
            match try_connect_existing(profile, client_kind, client_version).await {
                Ok(Some(mut connected)) => match connected.client.health().await {
                    Ok(health) if health.ok => return Ok(connected),
                    Ok(_) => {
                        last_err = Some(CoreError::new(
                            ErrorCode::Busy,
                            "daemon reported unhealthy status during startup",
                        ));
                    }
                    Err(err) => last_err = Some(err),
                },
                Ok(None) => {}
                Err(err) => last_err = Some(err),
            }

            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_millis(150));
        }

        Err(last_err.unwrap_or_else(|| {
            CoreError::new(
                ErrorCode::TransportDisconnected,
                format!(
                    "daemon failed to become ready within {:?} (executable: {})",
                    startup_timeout,
                    daemon_exe.display()
                ),
            )
        }))
    }
}

#[cfg(windows)]
async fn open_pipe_with_busy_retry(
    pipe_name: &str,
    busy_budget: Duration,
) -> Result<Option<NamedPipeClient>, CoreError> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY};

    let deadline = Instant::now() + busy_budget;
    loop {
        match ClientOptions::new().open(pipe_name) {
            Ok(client) => return Ok(Some(client)),
            Err(err) if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => {
                return Ok(None);
            }
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                if Instant::now() >= deadline {
                    return Err(CoreError::new(
                        ErrorCode::Busy,
                        "daemon named pipe stayed busy while connecting",
                    ));
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            Err(err) => {
                return Err(CoreError::new(
                    ErrorCode::TransportDisconnected,
                    format!("failed to connect to daemon named pipe: {err}"),
                ));
            }
        }
    }
}

#[cfg(windows)]
async fn perform_handshake(
    mut pipe: NamedPipeClient,
    client_kind: ClientKind,
    client_version: &str,
) -> Result<ConnectedClient, CoreError> {
    let req_id = RequestId::new();
    let req = Envelope::new(
        req_id,
        MessagePayload::HandshakeRequest(HandshakeRequest {
            client_kind,
            client_version: client_version.to_string(),
        }),
    );

    timeout(DEFAULT_REQUEST_TIMEOUT, write_frame(&mut pipe, &req))
        .await
        .map_err(|_| CoreError::new(ErrorCode::Busy, "handshake write timed out"))??;

    let resp = timeout(DEFAULT_REQUEST_TIMEOUT, read_frame(&mut pipe))
        .await
        .map_err(|_| CoreError::new(ErrorCode::Busy, "handshake read timed out"))??
        .ok_or_else(|| {
            CoreError::new(
                ErrorCode::TransportDisconnected,
                "daemon closed connection during handshake",
            )
        })?;

    if resp.protocol_version != PROTOCOL_MAJOR_VERSION {
        return Err(CoreError::new(
            ErrorCode::ProtocolMismatch,
            format!(
                "incompatible daemon protocol version: client={} daemon={}",
                PROTOCOL_MAJOR_VERSION, resp.protocol_version
            ),
        ));
    }

    match resp.payload {
        MessagePayload::HandshakeResponse(handshake) => Ok(ConnectedClient {
            client: IpcClient {
                pipe,
                request_timeout: DEFAULT_REQUEST_TIMEOUT,
            },
            handshake,
        }),
        MessagePayload::Error(err) => Err(err),
        other => Err(CoreError::new(
            ErrorCode::ProtocolMismatch,
            format!("unexpected handshake reply: {other:?}"),
        )),
    }
}

#[cfg(windows)]
fn resolve_adjacent_daemon_exe() -> Result<PathBuf, CoreError> {
    let current = std::env::current_exe().map_err(|err| {
        CoreError::new(
            ErrorCode::Internal,
            format!("failed to determine current executable path: {err}"),
        )
    })?;
    let dir = current.parent().ok_or_else(|| {
        CoreError::new(
            ErrorCode::Internal,
            "current executable has no parent directory",
        )
    })?;

    let direct = dir.join("weftleafd.exe");
    if direct.is_file() {
        return Ok(direct);
    }

    // When running integration tests (`target/debug/deps/*.exe`), check parent (`target/debug/`).
    if let Some(parent_dir) = dir.parent() {
        let parent_candidate = parent_dir.join("weftleafd.exe");
        if parent_candidate.is_file() {
            return Ok(parent_candidate);
        }
    }

    Err(CoreError::new(
        ErrorCode::NotFound,
        format!(
            "adjacent daemon executable not found at {}; build the full workspace first",
            direct.display()
        ),
    ))
}

#[cfg(windows)]
fn spawn_detached_daemon(
    daemon_exe: &std::path::Path,
    profile_dir: &std::path::Path,
) -> Result<(), CoreError> {
    let args = vec![
        "--profile-dir".to_string(),
        profile_dir.to_string_lossy().into_owned(),
    ];
    let (pid, broke_away) = crate::win_ipc::spawn_detached_no_inherit(daemon_exe, &args)?;
    if broke_away {
        debug!(
            pid,
            "spawned weftleafd with bInheritHandles=FALSE and job breakaway"
        );
    } else {
        warn!(
            pid,
            "spawned weftleafd with bInheritHandles=FALSE (parent job object denied breakaway)"
        );
    }
    Ok(())
}

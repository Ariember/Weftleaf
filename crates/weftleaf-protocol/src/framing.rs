use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use weftleaf_core::{CoreError, ErrorCode};

use crate::{Envelope, MAX_FRAME_BYTES};

/// Writes a length-prefixed UTF-8 JSON frame (4-byte little-endian length + body).
pub async fn write_frame<W>(writer: &mut W, envelope: &Envelope) -> Result<(), CoreError>
where
    W: AsyncWrite + Unpin,
{
    let payload = serde_json::to_vec(envelope).map_err(|err| {
        CoreError::new(
            ErrorCode::Internal,
            format!("failed to serialize IPC frame: {err}"),
        )
    })?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(CoreError::new(
            ErrorCode::TooLarge,
            format!(
                "IPC frame size {} exceeds maximum {} bytes",
                payload.len(),
                MAX_FRAME_BYTES
            ),
        ));
    }

    let len = u32::try_from(payload.len())
        .map_err(|_| CoreError::new(ErrorCode::TooLarge, "IPC frame length overflows u32"))?;
    writer
        .write_all(&len.to_le_bytes())
        .await
        .map_err(map_io_disconnect)?;
    writer
        .write_all(&payload)
        .await
        .map_err(map_io_disconnect)?;
    writer.flush().await.map_err(map_io_disconnect)?;
    Ok(())
}

/// Reads a length-prefixed UTF-8 JSON frame. Validates frame size before allocating.
pub async fn read_frame<R>(reader: &mut R) -> Result<Option<Envelope>, CoreError>
where
    R: AsyncRead + Unpin,
{
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => return Ok(None),
        Err(err) => return Err(map_io_disconnect(err)),
    }

    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 {
        return Err(CoreError::new(
            ErrorCode::ProtocolMismatch,
            "received empty IPC frame",
        ));
    }
    if len > MAX_FRAME_BYTES {
        return Err(CoreError::new(
            ErrorCode::TooLarge,
            format!("incoming IPC frame size {len} exceeds maximum {MAX_FRAME_BYTES} bytes"),
        ));
    }

    let mut body = vec![0u8; len];
    reader
        .read_exact(&mut body)
        .await
        .map_err(map_io_disconnect)?;

    let envelope: Envelope = serde_json::from_slice(&body).map_err(|err| {
        CoreError::new(
            ErrorCode::ProtocolMismatch,
            format!("invalid IPC frame payload: {err}"),
        )
    })?;
    Ok(Some(envelope))
}

fn map_io_disconnect(err: std::io::Error) -> CoreError {
    CoreError::new(
        ErrorCode::TransportDisconnected,
        format!("IPC transport I/O error: {err}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::{ClientKind, HandshakeRequest, MessagePayload};
    use weftleaf_core::RequestId;

    #[tokio::test]
    async fn roundtrips_valid_frame() {
        let env = Envelope::new(
            RequestId::new(),
            MessagePayload::HandshakeRequest(HandshakeRequest {
                client_kind: ClientKind::Cli,
                client_version: "0.1.0".into(),
                client_slug: None,
                client_token: None,
                client_pid: Some(4242),
            }),
        );
        let mut buf = Vec::new();
        write_frame(&mut buf, &env).await.unwrap();
        let mut cursor = std::io::Cursor::new(buf);
        let decoded = read_frame(&mut cursor).await.unwrap().unwrap();
        assert_eq!(decoded, env);
    }

    #[tokio::test]
    async fn rejects_oversized_frame_before_allocation() {
        let fake_len = ((MAX_FRAME_BYTES as u32) + 1).to_le_bytes();
        let mut cursor = std::io::Cursor::new(fake_len.to_vec());
        let err = read_frame(&mut cursor).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::TooLarge);
    }
}

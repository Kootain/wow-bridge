//! Length-prefixed MessagePack framing (`[u32_be length][MessagePack bytes]`).

use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use wb_types::ipc::MAX_IPC_FRAME_BYTES;
use wb_types::{WbError, WbResult};

/// Encode a value into `[u32_be len][named MessagePack bytes]`.
pub fn encode_frame<T: Serialize>(msg: &T) -> WbResult<Vec<u8>> {
    let body = rmp_serde::to_vec_named(msg)
        .map_err(|e| WbError::Ipc(format!("msgpack encode error: {e}")))?;
    if body.len() > MAX_IPC_FRAME_BYTES {
        return Err(WbError::Ipc(format!(
            "outbound frame {} bytes exceeds limit {}",
            body.len(),
            MAX_IPC_FRAME_BYTES
        )));
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Write a single framed MessagePack message and flush.
pub async fn write_frame<W, T>(writer: &mut W, msg: &T) -> WbResult<()>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let frame = encode_frame(msg)?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

/// Read one framed MessagePack message.
/// Returns `Ok(None)` on clean EOF right at a frame boundary.
pub async fn read_frame<R, T>(reader: &mut R) -> WbResult<Option<T>>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(WbError::Io(e)),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_IPC_FRAME_BYTES {
        return Err(WbError::Ipc(format!(
            "invalid incoming frame length: {len} (max {MAX_IPC_FRAME_BYTES})"
        )));
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    let val = rmp_serde::from_slice(&body)
        .map_err(|e| WbError::Ipc(format!("msgpack decode error: {e}")))?;
    Ok(Some(val))
}

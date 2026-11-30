use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use iroh::endpoint::{RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::state::{EntryState, safe_join};

pub const ALPN: &[u8] = b"filepass/sync/1";

const TAG_CONTROL: u8 = 0x01;
const TAG_CHUNK: u8 = 0x02;
const MAX_CONTROL_LEN: usize = 16 * 1024 * 1024;
const MAX_CHUNK_LEN: usize = 256 * 1024;

#[derive(Debug, Serialize, Deserialize)]
pub enum ControlMsg {
    Hello {
        protocol_version: u8,
        device_name: String,
        nonce: [u8; 16],
        auth_mac: [u8; 32],
        known_peers: Vec<String>,
    },
    HelloAck {
        device_name: String,
        nonce: [u8; 16],
        auth_mac: [u8; 32],
        known_peers: Vec<String>,
    },
    Manifest {
        entries: BTreeMap<String, EntryState>,
    },
    RequestFile {
        path: String,
    },
    FileHeader {
        path: String,
        size: u64,
        modified_ms: u64,
        updated_at_ms: u64,
        sha256: String,
    },
    FileNotFound {
        path: String,
    },
    FileEnd,
    PhaseDone,
    Error {
        message: String,
    },
}

async fn write_frame(send: &mut SendStream, tag: u8, payload: &[u8]) -> Result<()> {
    let len = u32::try_from(payload.len()).context("Frame exceeds u32 max length")?;
    let mut header = [0u8; 5];
    header[0] = tag;
    header[1..5].copy_from_slice(&len.to_be_bytes());
    send.write_all(&header).await?;
    send.write_all(payload).await?;
    Ok(())
}

async fn read_frame(recv: &mut RecvStream) -> Result<(u8, Vec<u8>)> {
    let mut header = [0u8; 5];
    recv.read_exact(&mut header).await?;
    let tag = header[0];
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    let max_len = match tag {
        TAG_CONTROL => MAX_CONTROL_LEN,
        TAG_CHUNK => MAX_CHUNK_LEN,
        other => bail!("Unknown frame tag: {other}"),
    };
    if len > max_len {
        bail!("Frame length {len} exceeds maximum {max_len}");
    }
    let mut payload = vec![0u8; len];
    recv.read_exact(&mut payload).await?;
    Ok((tag, payload))
}

pub async fn send_control(send: &mut SendStream, msg: &ControlMsg) -> Result<()> {
    let bytes = serde_json::to_vec(msg)?;
    write_frame(send, TAG_CONTROL, &bytes).await
}

pub async fn recv_control(recv: &mut RecvStream) -> Result<ControlMsg> {
    let (tag, payload) = read_frame(recv).await?;
    if tag != TAG_CONTROL {
        bail!("Expected control frame (0x01), got 0x{tag:02x}");
    }
    let msg = serde_json::from_slice(&payload)?;
    Ok(msg)
}

pub async fn send_file_stream(
    send: &mut SendStream,
    sync_dir: &Path,
    rel_path: &str,
    entry: &EntryState,
) -> Result<()> {
    let (size, modified_ms, updated_at_ms, sha256) = match entry {
        EntryState::Present {
            size,
            modified_ms,
            updated_at_ms,
            sha256,
        } => (*size, *modified_ms, *updated_at_ms, sha256.clone()),
        EntryState::Deleted { .. } => {
            send_control(
                send,
                &ControlMsg::FileNotFound {
                    path: rel_path.to_string(),
                },
            )
            .await?;
            return Ok(());
        }
    };

    let disk_path = safe_join(sync_dir, rel_path)?;
    let Ok(mut file) = tokio::fs::File::open(&disk_path).await else {
        send_control(
            send,
            &ControlMsg::FileNotFound {
                path: rel_path.to_string(),
            },
        )
        .await?;
        return Ok(());
    };

    send_control(
        send,
        &ControlMsg::FileHeader {
            path: rel_path.to_string(),
            size,
            modified_ms,
            updated_at_ms,
            sha256,
        },
    )
    .await?;

    let mut buf = vec![0u8; MAX_CHUNK_LEN];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        write_frame(send, TAG_CHUNK, &buf[..n]).await?;
    }

    send_control(send, &ControlMsg::FileEnd).await?;
    Ok(())
}

/// Receives a streamed file to a temporary path, verifies SHA-256, and atomically renames it.
pub async fn recv_file_stream(
    recv: &mut RecvStream,
    sync_dir: &Path,
    expected_rel_path: &str,
) -> Result<Option<EntryState>> {
    let (modified_ms, updated_at_ms, expected_sha256) = match recv_control(recv).await? {
        ControlMsg::FileNotFound { .. } => return Ok(None),
        ControlMsg::FileHeader {
            path,
            modified_ms,
            updated_at_ms,
            sha256,
            ..
        } => {
            if path != expected_rel_path {
                bail!("Peer sent unexpected path '{path}' for '{expected_rel_path}'");
            }
            (modified_ms, updated_at_ms, sha256)
        }
        other => bail!("Expected FileHeader or FileNotFound, got {other:?}"),
    };

    let target = safe_join(sync_dir, expected_rel_path)?;
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let tmp_name = format!(
        ".{}.filepass_tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("transfer")
    );
    let tmp_path = target.with_file_name(tmp_name);

    let mut tmp_file = tokio::fs::File::create(&tmp_path).await?;
    let mut hasher = Sha256::new();
    let mut received_size: u64 = 0;

    loop {
        let (tag, payload) = read_frame(recv).await?;
        match tag {
            TAG_CHUNK => {
                hasher.update(&payload);
                received_size += payload.len() as u64;
                tmp_file.write_all(&payload).await?;
            }
            TAG_CONTROL => {
                let msg: ControlMsg = serde_json::from_slice(&payload)?;
                match msg {
                    ControlMsg::FileEnd => break,
                    ControlMsg::Error { message } => {
                        let _ = tokio::fs::remove_file(&tmp_path).await;
                        bail!("Peer transfer error: {message}");
                    }
                    other => {
                        let _ = tokio::fs::remove_file(&tmp_path).await;
                        bail!("Unexpected control frame mid-transfer: {other:?}");
                    }
                }
            }
            _ => unreachable!(),
        }
    }

    tmp_file.flush().await?;
    drop(tmp_file);

    let actual_sha256 = hex::encode(hasher.finalize());
    if actual_sha256 != expected_sha256 {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        bail!("SHA-256 mismatch on {expected_rel_path}");
    }

    tokio::fs::rename(&tmp_path, &target).await?;

    let disk_modified_ms = tokio::fs::metadata(&target)
        .await
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(modified_ms);

    Ok(Some(EntryState::Present {
        size: received_size,
        modified_ms: disk_modified_ms,
        sha256: actual_sha256,
        updated_at_ms,
    }))
}

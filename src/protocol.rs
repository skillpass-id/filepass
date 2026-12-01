use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use iroh::endpoint::{RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::RwLock;

use crate::permissions::FolderScopeUpdate;
use crate::state::{DirState, EntryState, PARTIAL_DIR_NAME, hash_file, safe_join};

pub const ALPN: &[u8] = b"filepass/sync/1";
pub const LOCAL_CAPABILITIES: &[&str] = &["resume-v1", "dirs-v1", "scopes-v1"];

const TAG_CONTROL: u8 = 0x01;
const TAG_CHUNK: u8 = 0x02;
const MAX_CONTROL_LEN: usize = 16 * 1024 * 1024;
const MAX_CHUNK_LEN: usize = 1024 * 1024;
pub const WIRE_CHUNK_LEN: usize = 256 * 1024;
const FRAME_IO_TIMEOUT: Duration = Duration::from_secs(45);

fn is_zero(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferProgress {
    pub file_path: String,
    pub direction: String,
    pub peer_name: String,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub speed_bps: u64,
    #[serde(default)]
    pub resumed_from_bytes: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ControlMsg {
    Hello {
        protocol_version: u8,
        device_name: String,
        nonce: [u8; 16],
        auth_mac: [u8; 32],
        known_peers: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        capabilities: Vec<String>,
    },
    HelloAck {
        device_name: String,
        nonce: [u8; 16],
        auth_mac: [u8; 32],
        known_peers: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        capabilities: Vec<String>,
    },
    Manifest {
        entries: BTreeMap<String, EntryState>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        dirs: BTreeMap<String, DirState>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        folder_scopes: BTreeMap<String, Vec<String>>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        folder_scope_updates: BTreeMap<String, FolderScopeUpdate>,
    },
    RequestFile {
        path: String,
    },
    RequestFileFrom {
        path: String,
        offset: u64,
        expected_sha256: String,
    },
    FileHeader {
        path: String,
        size: u64,
        modified_ms: u64,
        updated_at_ms: u64,
        sha256: String,
        #[serde(default, skip_serializing_if = "is_zero")]
        offset: u64,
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
    tokio::time::timeout(FRAME_IO_TIMEOUT, async {
        send.write_all(&header).await?;
        send.write_all(payload).await?;
        Ok::<(), anyhow::Error>(())
    })
    .await
    .map_err(|_| anyhow::anyhow!("Timed out writing frame to peer"))??;
    Ok(())
}

async fn read_frame(recv: &mut RecvStream) -> Result<(u8, Vec<u8>)> {
    let mut header = [0u8; 5];
    tokio::time::timeout(FRAME_IO_TIMEOUT, recv.read_exact(&mut header))
        .await
        .map_err(|_| anyhow::anyhow!("Timed out reading frame header from peer"))??;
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
    tokio::time::timeout(FRAME_IO_TIMEOUT, recv.read_exact(&mut payload))
        .await
        .map_err(|_| anyhow::anyhow!("Timed out reading frame payload from peer"))??;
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

async fn update_progress(
    slot: Option<&Arc<RwLock<Option<TransferProgress>>>>,
    file_path: &str,
    direction: &str,
    peer_name: &str,
    bytes_done: u64,
    total_bytes: u64,
    resumed_from_bytes: u64,
    started: Instant,
) {
    let Some(slot) = slot else {
        return;
    };
    let elapsed = started.elapsed().as_secs_f64().max(0.05);
    let session_bytes = bytes_done.saturating_sub(resumed_from_bytes);
    let speed_bps = (session_bytes as f64 / elapsed) as u64;
    *slot.write().await = Some(TransferProgress {
        file_path: file_path.to_string(),
        direction: direction.to_string(),
        peer_name: peer_name.to_string(),
        bytes_done,
        total_bytes,
        speed_bps,
        resumed_from_bytes,
    });
}

async fn clear_progress(slot: Option<&Arc<RwLock<Option<TransferProgress>>>>) {
    if let Some(slot) = slot {
        *slot.write().await = None;
    }
}

/// Content-addressed path inside `<sync_dir>/.filepass-partial/<sha256>.part`.
pub fn partial_file_path(sync_dir: &Path, sha256: &str) -> PathBuf {
    let clean: String = sha256
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect();
    let stem = if clean.is_empty() {
        "transfer"
    } else {
        clean.as_str()
    };
    sync_dir.join(PARTIAL_DIR_NAME).join(format!("{stem}.part"))
}

/// Returns a resumable byte offset if a partial `.part` file exists with `0 < len < expected_size`.
pub fn existing_partial_offset(
    sync_dir: &Path,
    expected_sha256: &str,
    expected_size: u64,
) -> Option<u64> {
    if expected_size == 0 || expected_sha256.is_empty() {
        return None;
    }
    let part_path = partial_file_path(sync_dir, expected_sha256);
    let len = std::fs::metadata(&part_path).ok()?.len();
    if len == 0 {
        None
    } else if len < expected_size {
        Some(len)
    } else if len > expected_size {
        let _ = std::fs::remove_file(&part_path);
        None
    } else {
        None
    }
}

pub async fn send_file_stream(
    send: &mut SendStream,
    sync_dir: &Path,
    rel_path: &str,
    entry: &EntryState,
    requested_offset: u64,
    expected_sha256: Option<&str>,
    peer_name: &str,
    progress: Option<&Arc<RwLock<Option<TransferProgress>>>>,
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

    let actual_offset = if requested_offset > 0
        && requested_offset <= size
        && expected_sha256.is_some_and(|h| h == sha256)
    {
        file.seek(std::io::SeekFrom::Start(requested_offset)).await?;
        requested_offset
    } else {
        0
    };

    send_control(
        send,
        &ControlMsg::FileHeader {
            path: rel_path.to_string(),
            size,
            modified_ms,
            updated_at_ms,
            sha256,
            offset: actual_offset,
        },
    )
    .await?;

    let started = Instant::now();
    let mut last_ui_update = Instant::now();
    let mut sent_bytes: u64 = actual_offset;
    let mut buf = vec![0u8; WIRE_CHUNK_LEN];

    update_progress(
        progress,
        rel_path,
        "upload",
        peer_name,
        sent_bytes,
        size,
        actual_offset,
        started,
    )
    .await;

    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        if let Err(e) = write_frame(send, TAG_CHUNK, &buf[..n]).await {
            clear_progress(progress).await;
            return Err(e);
        }
        sent_bytes += n as u64;
        if last_ui_update.elapsed() >= Duration::from_millis(250) {
            update_progress(
                progress,
                rel_path,
                "upload",
                peer_name,
                sent_bytes,
                size,
                actual_offset,
                started,
            )
            .await;
            last_ui_update = Instant::now();
        }
    }

    send_control(send, &ControlMsg::FileEnd).await?;
    clear_progress(progress).await;
    Ok(())
}

/// Receives a streamed file into `.filepass-partial/<sha256>.part` (resumable),
/// verifies SHA-256, and atomically renames it to the target path.
pub async fn recv_file_stream(
    recv: &mut RecvStream,
    sync_dir: &Path,
    expected_rel_path: &str,
    peer_name: &str,
    progress: Option<&Arc<RwLock<Option<TransferProgress>>>>,
) -> Result<Option<EntryState>> {
    let (expected_size, modified_ms, updated_at_ms, expected_sha256, actual_offset) =
        match recv_control(recv).await? {
            ControlMsg::FileNotFound { .. } => return Ok(None),
            ControlMsg::FileHeader {
                path,
                size,
                modified_ms,
                updated_at_ms,
                sha256,
                offset,
            } => {
                if path != expected_rel_path {
                    bail!("Peer sent unexpected path '{path}' for '{expected_rel_path}'");
                }
                (size, modified_ms, updated_at_ms, sha256, offset)
            }
            other => bail!("Expected FileHeader or FileNotFound, got {other:?}"),
        };

    let target = safe_join(sync_dir, expected_rel_path)?;
    let part_path = partial_file_path(sync_dir, &expected_sha256);
    if let Some(parent) = part_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let mut part_file = if actual_offset > 0 {
        let mut f = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&part_path)
            .await
            .with_context(|| {
                format!(
                    "Failed to open partial file {} for resume at {actual_offset}",
                    part_path.display()
                )
            })?;
        let cur_len = f.metadata().await?.len();
        if cur_len < actual_offset {
            bail!("Partial file shorter than resumed offset ({cur_len} < {actual_offset})");
        }
        f.set_len(actual_offset).await?;
        f.seek(std::io::SeekFrom::Start(actual_offset)).await?;
        f
    } else {
        tokio::fs::File::create(&part_path).await?
    };

    let mut hasher = if actual_offset == 0 {
        Some(Sha256::new())
    } else {
        None
    };
    let mut received_size: u64 = actual_offset;
    let started = Instant::now();
    let mut last_ui_update = Instant::now();

    update_progress(
        progress,
        expected_rel_path,
        "download",
        peer_name,
        received_size,
        expected_size,
        actual_offset,
        started,
    )
    .await;

    loop {
        let (tag, payload) = match read_frame(recv).await {
            Ok(frame) => frame,
            Err(e) => {
                // Keep `.part` intact on network disconnect so the next session resumes cleanly.
                let _ = part_file.flush().await;
                clear_progress(progress).await;
                return Err(e);
            }
        };
        match tag {
            TAG_CHUNK => {
                if let Some(h) = hasher.as_mut() {
                    h.update(&payload);
                }
                received_size += payload.len() as u64;
                if let Err(e) = part_file.write_all(&payload).await {
                    let _ = part_file.flush().await;
                    clear_progress(progress).await;
                    return Err(e.into());
                }
                if last_ui_update.elapsed() >= Duration::from_millis(250) {
                    update_progress(
                        progress,
                        expected_rel_path,
                        "download",
                        peer_name,
                        received_size,
                        expected_size,
                        actual_offset,
                        started,
                    )
                    .await;
                    last_ui_update = Instant::now();
                }
            }
            TAG_CONTROL => {
                let msg: ControlMsg = serde_json::from_slice(&payload)?;
                match msg {
                    ControlMsg::FileEnd => break,
                    ControlMsg::Error { message } => {
                        let _ = tokio::fs::remove_file(&part_path).await;
                        clear_progress(progress).await;
                        bail!("Peer transfer error: {message}");
                    }
                    other => {
                        let _ = tokio::fs::remove_file(&part_path).await;
                        clear_progress(progress).await;
                        bail!("Unexpected control frame mid-transfer: {other:?}");
                    }
                }
            }
            _ => unreachable!(),
        }
    }

    part_file.flush().await?;
    drop(part_file);
    clear_progress(progress).await;

    let actual_sha256 = match hasher {
        Some(h) => hex::encode(h.finalize()),
        None => {
            let p = part_path.clone();
            tokio::task::spawn_blocking(move || hash_file(&p)).await??
        }
    };

    if actual_sha256 != expected_sha256 {
        let _ = tokio::fs::remove_file(&part_path).await;
        bail!("SHA-256 mismatch on {expected_rel_path}");
    }

    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::rename(&part_path, &target).await?;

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

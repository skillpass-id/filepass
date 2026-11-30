use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Local;
use iroh::{Endpoint, EndpointId, endpoint::presets};
use notify::{EventKind, RecursiveMode, Watcher};
use rand::RngCore;
use tokio::sync::{Mutex, mpsc, watch};

use crate::auth::{compute_hello_mac, derive_room_auth_key};
use crate::config::{Config, PeerStore, peers_file_path, state_file_path};
use crate::protocol::{
    ALPN, ControlMsg, recv_control, recv_file_stream, send_control, send_file_stream,
};
use crate::state::{
    EntryState, SyncState, compute_sync_plan, move_to_trash, reconcile_local_dir, should_ignore,
};

#[derive(Debug, Clone)]
pub struct EngineStatus {
    pub endpoint_id: String,
    pub connected_peers: usize,
    pub known_peers: usize,
    pub last_sync: Option<String>,
    pub paused: bool,
    pub state_label: String,
}

#[derive(Debug)]
pub enum EngineCommand {
    SyncNow,
    TogglePause,
    Shutdown,
}

struct NodeCtx {
    cfg: Config,
    self_id: String,
    room_auth_key: [u8; 32],
    state_path: PathBuf,
    peers_path: PathBuf,
    sync_lock: Mutex<()>,
    peers: Mutex<PeerStore>,
    suppress_watch_until: StdMutex<Option<std::time::Instant>>,
}

impl NodeCtx {
    fn mark_internal_write(&self) {
        if let Ok(mut guard) = self.suppress_watch_until.lock() {
            *guard = Some(std::time::Instant::now() + Duration::from_secs(2));
        }
    }

    fn is_watch_suppressed(&self) -> bool {
        self.suppress_watch_until
            .lock()
            .ok()
            .and_then(|g| *g)
            .is_some_and(|until| std::time::Instant::now() < until)
    }

    async fn known_peers_vec(&self) -> Vec<String> {
        let guard = self.peers.lock().await;
        guard.peers.iter().cloned().collect()
    }

    async fn merge_peers(&self, incoming_ids: &[String], remote_id: &str) {
        let mut guard = self.peers.lock().await;
        let iter = incoming_ids
            .iter()
            .map(|s| s.as_str())
            .chain(std::iter::once(remote_id));
        if let Err(e) = guard.merge_and_save_to(&self.peers_path, iter, &self.self_id) {
            eprintln!("[peers] Failed to save peers: {e}");
        }
    }

    async fn reconcile_and_load_state(&self) -> Result<SyncState> {
        let mut state = SyncState::load(&self.state_path)?;
        if reconcile_local_dir(&self.cfg.sync_dir, &mut state)? {
            state.save(&self.state_path)?;
        }
        Ok(state)
    }
}

pub async fn run_engine(
    cfg: Config,
    mut cmd_rx: mpsc::Receiver<EngineCommand>,
    status_tx: watch::Sender<EngineStatus>,
) -> Result<()> {
    std::fs::create_dir_all(&cfg.sync_dir)
        .with_context(|| format!("Failed to create sync dir {}", cfg.sync_dir.display()))?;

    let secret_key = cfg.load_or_create_device_secret()?;
    let room_auth_key = derive_room_auth_key(&cfg.normalized_key);
    let state_path = state_file_path()?;
    let peers_path = peers_file_path()?;

    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(secret_key)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .context("Failed to bind iroh P2P endpoint")?;

    let self_id = endpoint.id().to_string();
    let peer_store = PeerStore::load_from_path(&peers_path, &cfg, &self_id)?;
    let initial_peers = peer_store.peers.len();

    let ctx = Arc::new(NodeCtx {
        cfg: cfg.clone(),
        self_id: self_id.clone(),
        room_auth_key,
        state_path,
        peers_path,
        sync_lock: Mutex::new(()),
        peers: Mutex::new(peer_store),
        suppress_watch_until: StdMutex::new(None),
    });

    {
        let _lock = ctx.sync_lock.lock().await;
        let _ = ctx.reconcile_and_load_state().await;
    }

    let _ = status_tx.send(EngineStatus {
        endpoint_id: self_id.clone(),
        connected_peers: 0,
        known_peers: initial_peers,
        last_sync: None,
        paused: false,
        state_label: "Csatlakozás a hálózathoz…".to_string(),
    });

    endpoint.online().await;

    let _ = status_tx.send(EngineStatus {
        endpoint_id: self_id.clone(),
        connected_peers: 0,
        known_peers: initial_peers,
        last_sync: None,
        paused: false,
        state_label: "Online — várakozás társgépre".to_string(),
    });

    // Spawn incoming QUIC connection handler.
    let accept_ep = endpoint.clone();
    let accept_ctx = Arc::clone(&ctx);
    let accept_status = status_tx.clone();
    let accept_handle = tokio::spawn(async move {
        while let Some(incoming) = accept_ep.accept().await {
            let ctx_cloned = Arc::clone(&accept_ctx);
            let status_cloned = accept_status.clone();
            tokio::spawn(async move {
                match handle_incoming_connection(incoming, &ctx_cloned).await {
                    Ok(changed) => {
                        let known = ctx_cloned.peers.lock().await.peers.len();
                        let now_str = Local::now().format("%H:%M:%S").to_string();
                        status_cloned.send_modify(|st| {
                            st.known_peers = known;
                            st.connected_peers = st.connected_peers.max(1);
                            st.last_sync = Some(now_str);
                            if !st.paused {
                                st.state_label = if changed {
                                    "Online — szinkronizálva".to_string()
                                } else {
                                    "Online — naprakész".to_string()
                                };
                            }
                        });
                    }
                    Err(e) => {
                        eprintln!("[incoming] Session error: {e:#}");
                    }
                }
            });
        }
    });

    // Spawn filesystem watcher with debouncing.
    let (watch_tx, mut watch_rx) = mpsc::channel::<()>(8);
    let watch_ctx = Arc::clone(&ctx);
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(event) = res {
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            if watch_ctx.is_watch_suppressed() {
                return;
            }
            let relevant = event.paths.iter().any(|p| {
                p.strip_prefix(&watch_ctx.cfg.sync_dir)
                    .ok()
                    .map(|rel| !should_ignore(&rel.to_string_lossy().replace('\\', "/")))
                    .unwrap_or(false)
            });
            if relevant {
                let _ = watch_tx.try_send(());
            }
        }
    })
    .context("Failed to start filesystem watcher")?;

    watcher
        .watch(&cfg.sync_dir, RecursiveMode::Recursive)
        .with_context(|| format!("Failed to watch {}", cfg.sync_dir.display()))?;

    let mut interval = tokio::time::interval(Duration::from_secs(cfg.sync_interval_secs));
    let mut paused = false;

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(EngineCommand::SyncNow) => {
                        if !paused {
                            run_sync_round(&endpoint, &ctx, &status_tx).await;
                        }
                    }
                    Some(EngineCommand::TogglePause) => {
                        paused = !paused;
                        status_tx.send_modify(|st| {
                            st.paused = paused;
                            st.state_label = if paused {
                                "Szüneteltetve".to_string()
                            } else {
                                "Online — szinkronizálás…".to_string()
                            };
                        });
                        if !paused {
                            run_sync_round(&endpoint, &ctx, &status_tx).await;
                        }
                    }
                    Some(EngineCommand::Shutdown) | None => {
                        break;
                    }
                }
            }
            Some(_) = watch_rx.recv() => {
                // Coalesce burst file events.
                tokio::time::sleep(Duration::from_millis(800)).await;
                while watch_rx.try_recv().is_ok() {}
                if !paused {
                    run_sync_round(&endpoint, &ctx, &status_tx).await;
                }
            }
            _ = interval.tick() => {
                if !paused {
                    run_sync_round(&endpoint, &ctx, &status_tx).await;
                }
            }
        }
    }

    drop(watcher);
    accept_handle.abort();
    endpoint.close().await;
    Ok(())
}

async fn run_sync_round(
    endpoint: &Endpoint,
    ctx: &Arc<NodeCtx>,
    status_tx: &watch::Sender<EngineStatus>,
) {
    {
        let _lock = ctx.sync_lock.lock().await;
        if let Err(e) = ctx.reconcile_and_load_state().await {
            eprintln!("[reconcile] Error: {e:#}");
        }
    }

    let peer_ids: Vec<String> = {
        let guard = ctx.peers.lock().await;
        guard.peers.iter().cloned().collect()
    };

    let mut reachable = 0usize;
    for peer_str in &peer_ids {
        let Ok(peer_id) = peer_str.parse::<EndpointId>() else {
            continue;
        };
        let fut = run_outgoing_session(endpoint, peer_id, peer_id, ctx);
        match tokio::time::timeout(Duration::from_secs(20), fut).await {
            Ok(Ok(_changed)) => {
                reachable += 1;
            }
            Ok(Err(e)) => {
                eprintln!("[sync] Peer {} unreachable/error: {e:#}", &peer_str[..8.min(peer_str.len())]);
            }
            Err(_) => {
                eprintln!("[sync] Peer {} timed out", &peer_str[..8.min(peer_str.len())]);
            }
        }
    }

    let known = ctx.peers.lock().await.peers.len();
    let now_str = Local::now().format("%H:%M:%S").to_string();
    status_tx.send_modify(|st| {
        st.connected_peers = reachable;
        st.known_peers = known;
        if reachable > 0 {
            st.last_sync = Some(now_str);
            if !st.paused {
                st.state_label = format!("Online ({} aktív gép)", reachable + 1);
            }
        } else if !st.paused {
            st.state_label = "Online — várakozás társgépre".to_string();
        }
    });
}

async fn apply_pull_phase(
    ctx: &NodeCtx,
    send: &mut iroh::endpoint::SendStream,
    recv: &mut iroh::endpoint::RecvStream,
    local_state: &mut SyncState,
    remote_state: &SyncState,
) -> Result<bool> {
    let plan = compute_sync_plan(local_state, remote_state);
    let mut changed = false;

    for (path, deleted_at_ms) in plan.adopt_tombstones {
        local_state
            .entries
            .insert(path, EntryState::Deleted { deleted_at_ms });
        changed = true;
    }

    for (path, deleted_at_ms) in plan.trash_files {
        ctx.mark_internal_write();
        if let Err(e) = move_to_trash(&ctx.cfg.sync_dir, &path) {
            eprintln!("[trash] Could not move {path} to trash: {e:#}");
            continue;
        }
        local_state
            .entries
            .insert(path.clone(), EntryState::Deleted { deleted_at_ms });
        println!("[sync] Moved deleted file to trash: {path}");
        changed = true;
    }

    for path in plan.pull_files {
        send_control(send, &ControlMsg::RequestFile { path: path.clone() }).await?;
        ctx.mark_internal_write();
        if let Some(new_entry) = recv_file_stream(recv, &ctx.cfg.sync_dir, &path).await? {
            local_state.entries.insert(path.clone(), new_entry);
            println!("[sync] Synced file from peer: {path}");
            changed = true;
        }
    }

    if changed {
        local_state.save(&ctx.state_path)?;
    }
    send_control(send, &ControlMsg::PhaseDone).await?;
    Ok(changed)
}

async fn serve_pull_phase(
    ctx: &NodeCtx,
    send: &mut iroh::endpoint::SendStream,
    recv: &mut iroh::endpoint::RecvStream,
    local_state: &SyncState,
) -> Result<()> {
    loop {
        match recv_control(recv).await? {
            ControlMsg::RequestFile { path } => {
                match local_state.entries.get(&path) {
                    Some(entry) => {
                        send_file_stream(send, &ctx.cfg.sync_dir, &path, entry).await?;
                    }
                    None => {
                        send_control(send, &ControlMsg::FileNotFound { path }).await?;
                    }
                }
            }
            ControlMsg::PhaseDone => break,
            ControlMsg::Error { message } => bail!("Peer aborted with error: {message}"),
            other => bail!("Unexpected control message during serve phase: {other:?}"),
        }
    }
    Ok(())
}

async fn run_outgoing_session<A: Into<iroh::EndpointAddr>>(
    endpoint: &Endpoint,
    remote_addr: A,
    remote_id: EndpointId,
    ctx: &NodeCtx,
) -> Result<bool> {
    let conn = endpoint.connect(remote_addr, ALPN).await?;
    let remote_id_str = remote_id.to_string();
    let (mut send, mut recv) = conn.open_bi().await?;

    let mut nonce_c = [0u8; 16];
    rand::rng().fill_bytes(&mut nonce_c);
    let auth_mac = compute_hello_mac(
        &ctx.room_auth_key,
        "hello",
        &ctx.self_id,
        &remote_id_str,
        &nonce_c,
    );
    let known_peers = ctx.known_peers_vec().await;

    send_control(
        &mut send,
        &ControlMsg::Hello {
            protocol_version: 1,
            device_name: ctx.cfg.device_name.clone(),
            nonce: nonce_c,
            auth_mac,
            known_peers,
        },
    )
    .await?;

    let (nonce_s, peer_mac, remote_peers) = match recv_control(&mut recv).await? {
        ControlMsg::HelloAck {
            nonce,
            auth_mac,
            known_peers,
            ..
        } => (nonce, auth_mac, known_peers),
        ControlMsg::Error { message } => bail!("Peer rejected connection: {message}"),
        other => bail!("Expected HelloAck, got {other:?}"),
    };

    let mut combined_nonces = [0u8; 32];
    combined_nonces[..16].copy_from_slice(&nonce_c);
    combined_nonces[16..].copy_from_slice(&nonce_s);
    let expected_mac = compute_hello_mac(
        &ctx.room_auth_key,
        "hello_ack",
        &remote_id_str,
        &ctx.self_id,
        &combined_nonces,
    );
    if peer_mac != expected_mac {
        bail!("Peer HelloAck authentication failed (mismatched FILEPASS_KEY)");
    }

    ctx.merge_peers(&remote_peers, &remote_id_str).await;

    let _lock = ctx.sync_lock.lock().await;
    let mut local_state = ctx.reconcile_and_load_state().await?;
    send_control(
        &mut send,
        &ControlMsg::Manifest {
            entries: local_state.entries.clone(),
        },
    )
    .await?;

    let remote_entries = match recv_control(&mut recv).await? {
        ControlMsg::Manifest { entries } => entries,
        other => bail!("Expected Manifest, got {other:?}"),
    };
    let remote_state = SyncState {
        entries: remote_entries,
    };

    let changed = apply_pull_phase(ctx, &mut send, &mut recv, &mut local_state, &remote_state).await?;
    serve_pull_phase(ctx, &mut send, &mut recv, &local_state).await?;

    let _ = send.finish();
    conn.close(0u32.into(), b"done");
    Ok(changed)
}

async fn handle_incoming_connection(incoming: iroh::endpoint::Incoming, ctx: &NodeCtx) -> Result<bool> {
    let conn = incoming.await?;
    let remote_id_str = conn.remote_id().to_string();
    let (mut send, mut recv) = conn.accept_bi().await?;

    let (protocol_version, nonce_c, peer_mac, remote_peers) = match recv_control(&mut recv).await? {
        ControlMsg::Hello {
            protocol_version,
            nonce,
            auth_mac,
            known_peers,
            ..
        } => (protocol_version, nonce, auth_mac, known_peers),
        other => bail!("Expected Hello, got {other:?}"),
    };

    if protocol_version != 1 {
        let _ = send_control(
            &mut send,
            &ControlMsg::Error {
                message: format!("Unsupported protocol version {protocol_version}"),
            },
        )
        .await;
        bail!("Unsupported protocol version {protocol_version}");
    }

    let expected_mac = compute_hello_mac(
        &ctx.room_auth_key,
        "hello",
        &remote_id_str,
        &ctx.self_id,
        &nonce_c,
    );
    if peer_mac != expected_mac {
        let _ = send_control(
            &mut send,
            &ControlMsg::Error {
                message: "Authentication failed: FILEPASS_KEY mismatch".to_string(),
            },
        )
        .await;
        bail!("Rejected unauthorized peer {remote_id_str}");
    }

    ctx.merge_peers(&remote_peers, &remote_id_str).await;

    let mut nonce_s = [0u8; 16];
    rand::rng().fill_bytes(&mut nonce_s);
    let mut combined_nonces = [0u8; 32];
    combined_nonces[..16].copy_from_slice(&nonce_c);
    combined_nonces[16..].copy_from_slice(&nonce_s);
    let ack_mac = compute_hello_mac(
        &ctx.room_auth_key,
        "hello_ack",
        &ctx.self_id,
        &remote_id_str,
        &combined_nonces,
    );

    let known_peers: BTreeSet<String> = ctx.peers.lock().await.peers.clone();
    send_control(
        &mut send,
        &ControlMsg::HelloAck {
            device_name: ctx.cfg.device_name.clone(),
            nonce: nonce_s,
            auth_mac: ack_mac,
            known_peers: known_peers.into_iter().collect(),
        },
    )
    .await?;

    let _lock = ctx.sync_lock.lock().await;
    let mut local_state = ctx.reconcile_and_load_state().await?;

    let remote_entries = match recv_control(&mut recv).await? {
        ControlMsg::Manifest { entries } => entries,
        other => bail!("Expected Manifest, got {other:?}"),
    };
    let remote_state = SyncState {
        entries: remote_entries,
    };

    send_control(
        &mut send,
        &ControlMsg::Manifest {
            entries: local_state.entries.clone(),
        },
    )
    .await?;

    serve_pull_phase(ctx, &mut send, &mut recv, &local_state).await?;
    let changed = apply_pull_phase(ctx, &mut send, &mut recv, &mut local_state, &remote_state).await?;

    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(2), recv.read_to_end(16)).await;
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthMode, derive_host_secret_key, generate_sync_key, normalize_key};
    use crate::config::Role;
    use crate::state::{TRASH_DIR_NAME, now_unix_ms};

    fn test_ctx(dir: PathBuf, key: &str, role: Role, self_id: String) -> Arc<NodeCtx> {
        let norm = normalize_key(key).unwrap();
        let cfg = Config {
            key: key.to_string(),
            normalized_key: norm.clone(),
            role,
            sync_dir: dir.join("sync"),
            device_name: format!("test-{}", role.as_str()),
            sync_interval_secs: 15,
            auth_mode: AuthMode::PreSharedKey {
                key: key.to_string(),
            },
        };
        std::fs::create_dir_all(&cfg.sync_dir).unwrap();
        let state_path = dir.join("state.json");
        let peers_path = dir.join("peers.json");
        let peer_store = PeerStore::load_from_path(&peers_path, &cfg, &self_id).unwrap();
        Arc::new(NodeCtx {
            cfg,
            self_id,
            room_auth_key: derive_room_auth_key(&norm),
            state_path,
            peers_path,
            sync_lock: Mutex::new(()),
            peers: Mutex::new(peer_store),
            suppress_watch_until: StdMutex::new(None),
        })
    }

    #[tokio::test]
    async fn e2e_two_peers_sync_and_reject_wrong_key() {
        let base = std::env::temp_dir().join(format!("filepass_e2e_{}", now_unix_ms()));
        let dir_a = base.join("node_a");
        let dir_b = base.join("node_b");
        let dir_c = base.join("node_c");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::create_dir_all(&dir_c).unwrap();

        let key = generate_sync_key();
        let norm = normalize_key(&key).unwrap();
        let host_secret = derive_host_secret_key(&norm);

        let ep_a = Endpoint::builder(presets::Minimal)
            .secret_key(host_secret)
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .unwrap();
        let ep_b = Endpoint::builder(presets::Minimal)
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .unwrap();
        let ep_c = Endpoint::builder(presets::Minimal)
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .unwrap();

        let ctx_a = test_ctx(dir_a, &key, Role::Host, ep_a.id().to_string());
        let ctx_b = test_ctx(dir_b, &key, Role::Peer, ep_b.id().to_string());
        let wrong_key = generate_sync_key();
        let ctx_c = test_ctx(dir_c, &wrong_key, Role::Peer, ep_c.id().to_string());

        std::fs::write(ctx_a.cfg.sync_dir.join("from_a.txt"), b"hello from A").unwrap();
        std::fs::create_dir_all(ctx_b.cfg.sync_dir.join("sub")).unwrap();
        std::fs::write(ctx_b.cfg.sync_dir.join("sub/from_b.txt"), b"hello from B").unwrap();

        let accept_a = ep_a.clone();
        let accept_ctx = Arc::clone(&ctx_a);
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                if let Some(incoming) = accept_a.accept().await {
                    let c = Arc::clone(&accept_ctx);
                    tokio::spawn(async move {
                        let _ = handle_incoming_connection(incoming, &c).await;
                    });
                }
            }
        });

        // 1. Bidirectional sync between A and B.
        run_outgoing_session(&ep_b, ep_a.addr(), ep_a.id(), &ctx_b)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(ctx_b.cfg.sync_dir.join("from_a.txt")).unwrap(),
            b"hello from A"
        );
        assert_eq!(
            std::fs::read(ctx_a.cfg.sync_dir.join("sub/from_b.txt")).unwrap(),
            b"hello from B"
        );

        // 2. Delete on B -> safe trash on A after next sync.
        tokio::time::sleep(Duration::from_millis(20)).await;
        std::fs::remove_file(ctx_b.cfg.sync_dir.join("from_a.txt")).unwrap();
        run_outgoing_session(&ep_b, ep_a.addr(), ep_a.id(), &ctx_b)
            .await
            .unwrap();

        assert!(!ctx_a.cfg.sync_dir.join("from_a.txt").exists());
        assert!(ctx_a.cfg.sync_dir.join(TRASH_DIR_NAME).exists());

        // 3. Peer C with wrong key must be rejected.
        let wrong_res = run_outgoing_session(&ep_c, ep_a.addr(), ep_a.id(), &ctx_c).await;
        assert!(wrong_res.is_err());

        server.abort();
        ep_a.close().await;
        ep_b.close().await;
        ep_c.close().await;
        let _ = std::fs::remove_dir_all(&base);
    }
}

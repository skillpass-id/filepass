use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Local;
use iroh::{Endpoint, EndpointId, TransportAddr, endpoint::presets};
use iroh_mdns_address_lookup::MdnsAddressLookup;
use notify::{EventKind, RecursiveMode, Watcher as NotifyWatcher};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock, mpsc, watch};

use crate::auth::{compute_hello_mac, derive_room_auth_key};
use crate::config::{
    Config, PeerStore, peer_snapshots_file_path, peers_file_path, permissions_file_path,
    state_file_path,
};
use crate::permissions::{
    FolderPermissions, FolderScopeUpdate, FolderVisibility, normalize_folder_key,
};
use crate::protocol::{
    ALPN, ControlMsg, LOCAL_CAPABILITIES, TransferProgress, existing_partial_offset,
    partial_file_path, recv_control, recv_file_stream, send_control, send_file_stream,
};
use crate::state::{
    DirState, EntryState, IgnoreRules, SyncState, compute_sync_plan, find_trashed_file_by_hash,
    hash_file, move_to_trash, now_unix_ms, reconcile_local_dir, remove_empty_dir_safely, safe_join,
    save_conflict_copy, should_ignore,
};
use crate::updater::{UpdateStatus, check_updates_status};

#[derive(Debug, Clone, Serialize)]
pub struct EngineStatus {
    pub endpoint_id: String,
    pub connected_peers: usize,
    pub known_peers: usize,
    pub last_sync: Option<String>,
    pub paused: bool,
    pub state_label: String,
    pub available_update: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerSnapshot {
    pub endpoint_id: String,
    pub device_name: String,
    pub online: bool,
    pub connection_kind: String,
    pub last_seen_ms: u64,
    pub manifest: BTreeMap<String, EntryState>,
}

#[derive(Debug)]
pub enum EngineCommand {
    SyncNow,
    TogglePause,
    CheckUpdates,
    Shutdown,
}

pub struct DashboardHandle {
    pub cfg: Config,
    pub status: watch::Receiver<EngineStatus>,
    pub local_state: RwLock<SyncState>,
    pub peer_snapshots: RwLock<BTreeMap<String, PeerSnapshot>>,
    pub permissions: Arc<RwLock<FolderPermissions>>,
    pub active_transfer: Arc<RwLock<Option<TransferProgress>>>,
    pub updater: RwLock<UpdateStatus>,
    pub restart_flag: Arc<AtomicBool>,
    pub cmd_tx: mpsc::Sender<EngineCommand>,
}

impl DashboardHandle {
    pub fn new(
        cfg: Config,
        status: watch::Receiver<EngineStatus>,
        cmd_tx: mpsc::Sender<EngineCommand>,
    ) -> Self {
        let local_state = state_file_path()
            .ok()
            .and_then(|p| SyncState::load(&p).ok())
            .unwrap_or_default();
        let peer_snapshots = peer_snapshots_file_path()
            .ok()
            .map(|p| load_peer_snapshots(&p))
            .unwrap_or_default();
        let permissions = permissions_file_path()
            .ok()
            .and_then(|p| FolderPermissions::load(&p).ok())
            .unwrap_or_default();
        let update_init = UpdateStatus::initial(&cfg.update_repo);
        Self {
            cfg,
            status,
            local_state: RwLock::new(local_state),
            peer_snapshots: RwLock::new(peer_snapshots),
            permissions: Arc::new(RwLock::new(permissions)),
            active_transfer: Arc::new(RwLock::new(None)),
            updater: RwLock::new(update_init),
            restart_flag: Arc::new(AtomicBool::new(false)),
            cmd_tx,
        }
    }
}

fn load_peer_snapshots(path: &Path) -> BTreeMap<String, PeerSnapshot> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn save_peer_snapshots(path: &Path, snaps: &BTreeMap<String, PeerSnapshot>) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(snaps)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn is_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

fn classify_connection_kind(conn: &iroh::endpoint::Connection) -> String {
    let paths = conn.paths();
    if let Some(selected) = paths.iter().find(|p| p.is_selected()) {
        return match selected.remote_addr() {
            TransportAddr::Ip(sock) if is_lan_ip(sock.ip()) => "lan".to_string(),
            TransportAddr::Ip(_) => "direct".to_string(),
            TransportAddr::Relay(_) => "relay".to_string(),
            _ => "relay".to_string(),
        };
    }
    for p in paths.iter() {
        if let TransportAddr::Ip(sock) = p.remote_addr() {
            return if is_lan_ip(sock.ip()) {
                "lan".to_string()
            } else {
                "direct".to_string()
            };
        }
    }
    "relay".to_string()
}

struct ActivePeerGuard {
    active_peers: Arc<StdMutex<HashSet<String>>>,
    peer_id: String,
}

impl Drop for ActivePeerGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.active_peers.lock() {
            guard.remove(&self.peer_id);
        }
    }
}

struct NodeCtx {
    cfg: Config,
    self_id: String,
    room_auth_key: [u8; 32],
    state_path: PathBuf,
    peers_path: PathBuf,
    snapshots_path: PathBuf,
    permissions_path: PathBuf,
    sync_lock: Mutex<()>,
    peers: Mutex<PeerStore>,
    active_peers: Arc<StdMutex<HashSet<String>>>,
    dashboard: Option<Arc<DashboardHandle>>,
    suppress_watch_until: StdMutex<Option<std::time::Instant>>,
}

impl NodeCtx {
    fn try_acquire_peer(&self, peer_id: &str) -> Option<ActivePeerGuard> {
        let mut guard = self.active_peers.lock().ok()?;
        if guard.contains(peer_id) {
            return None;
        }
        guard.insert(peer_id.to_string());
        Some(ActivePeerGuard {
            active_peers: Arc::clone(&self.active_peers),
            peer_id: peer_id.to_string(),
        })
    }

    fn is_peer_active(&self, peer_id: &str) -> bool {
        self.active_peers
            .lock()
            .ok()
            .is_some_and(|g| g.contains(peer_id))
    }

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

    fn progress_slot(&self) -> Option<&Arc<RwLock<Option<TransferProgress>>>> {
        self.dashboard.as_ref().map(|d| &d.active_transfer)
    }

    async fn current_permissions(&self) -> FolderPermissions {
        if let Some(dash) = &self.dashboard {
            return dash.permissions.read().await.clone();
        }
        FolderPermissions::load(&self.permissions_path).unwrap_or_default()
    }

    async fn adopt_folder_scope_updates(
        &self,
        legacy_scopes: &BTreeMap<String, Vec<String>>,
        scope_updates: &BTreeMap<String, FolderScopeUpdate>,
    ) {
        if legacy_scopes.is_empty() && scope_updates.is_empty() {
            return;
        }
        let apply = |perms: &mut FolderPermissions| -> bool {
            let mut updated = perms.apply_scope_updates(&self.self_id, scope_updates);
            for (folder, allowed_peers) in legacy_scopes {
                if scope_updates.contains_key(folder) {
                    continue;
                }
                let key = normalize_folder_key(folder);
                if key.is_empty()
                    || should_ignore(&key)
                    || perms.rules.contains_key(&key)
                    || perms.rule_updated_at_ms.contains_key(&key)
                {
                    continue;
                }
                let clean_allowed: Vec<String> = allowed_peers
                    .iter()
                    .filter(|p| !p.is_empty() && p.as_str() != self.self_id)
                    .cloned()
                    .collect();
                if clean_allowed.is_empty() {
                    continue;
                }
                perms.set_rule_at(
                    &key,
                    FolderVisibility::SelectedPeers {
                        allowed_peers: clean_allowed,
                        read_only_peers: Vec::new(),
                    },
                    1,
                );
                updated = true;
            }
            updated
        };

        if let Some(dash) = &self.dashboard {
            let mut perms = dash.permissions.write().await;
            if apply(&mut perms)
                && let Err(e) = perms.save(&self.permissions_path)
            {
                eprintln!("[permissions] Failed to save adopted scopes: {e:#}");
            }
        } else {
            let mut perms = FolderPermissions::load(&self.permissions_path).unwrap_or_default();
            if apply(&mut perms)
                && let Err(e) = perms.save(&self.permissions_path)
            {
                eprintln!("[permissions] Failed to save adopted scopes: {e:#}");
            }
        }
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
        let sync_dir = self.cfg.sync_dir.clone();
        let state_path = self.state_path.clone();
        let state = tokio::task::spawn_blocking(move || -> Result<SyncState> {
            let mut state = SyncState::load(&state_path)?;
            if reconcile_local_dir(&sync_dir, &mut state)? {
                state.save(&state_path)?;
            }
            Ok(state)
        })
        .await??;

        if let Some(dash) = &self.dashboard {
            *dash.local_state.write().await = state.clone();
        }
        Ok(state)
    }

    async fn publish_local_state(&self, state: &SyncState) {
        if let Some(dash) = &self.dashboard {
            *dash.local_state.write().await = state.clone();
        }
    }

    async fn mark_peer_online(
        &self,
        endpoint_id: &str,
        device_name: &str,
        connection_kind: &str,
    ) {
        let Some(dash) = &self.dashboard else {
            return;
        };
        let mut guard = dash.peer_snapshots.write().await;
        let existing_manifest = guard
            .get(endpoint_id)
            .map(|s| s.manifest.clone())
            .unwrap_or_default();
        guard.insert(
            endpoint_id.to_string(),
            PeerSnapshot {
                endpoint_id: endpoint_id.to_string(),
                device_name: device_name.to_string(),
                online: true,
                connection_kind: connection_kind.to_string(),
                last_seen_ms: now_unix_ms(),
                manifest: existing_manifest,
            },
        );
        let _ = save_peer_snapshots(&self.snapshots_path, &guard);
    }

    async fn record_peer_snapshot(
        &self,
        endpoint_id: &str,
        device_name: &str,
        connection_kind: &str,
        manifest: BTreeMap<String, EntryState>,
    ) {
        let Some(dash) = &self.dashboard else {
            return;
        };
        let snap = PeerSnapshot {
            endpoint_id: endpoint_id.to_string(),
            device_name: device_name.to_string(),
            online: true,
            connection_kind: connection_kind.to_string(),
            last_seen_ms: now_unix_ms(),
            manifest,
        };
        let mut guard = dash.peer_snapshots.write().await;
        guard.insert(endpoint_id.to_string(), snap);
        let _ = save_peer_snapshots(&self.snapshots_path, &guard);
    }

    async fn mark_peer_offline(&self, endpoint_id: &str) {
        if self.is_peer_active(endpoint_id) {
            return;
        }
        let Some(dash) = &self.dashboard else {
            return;
        };
        let mut guard = dash.peer_snapshots.write().await;
        if let Some(snap) = guard.get_mut(endpoint_id) {
            snap.online = false;
            let _ = save_peer_snapshots(&self.snapshots_path, &guard);
        } else {
            let short = &endpoint_id[..8.min(endpoint_id.len())];
            guard.insert(
                endpoint_id.to_string(),
                PeerSnapshot {
                    endpoint_id: endpoint_id.to_string(),
                    device_name: format!("Gép ({short}…)"),
                    online: false,
                    connection_kind: "offline".to_string(),
                    last_seen_ms: 0,
                    manifest: BTreeMap::new(),
                },
            );
            let _ = save_peer_snapshots(&self.snapshots_path, &guard);
        }
    }
}

pub async fn run_engine(
    cfg: Config,
    mut cmd_rx: mpsc::Receiver<EngineCommand>,
    status_tx: watch::Sender<EngineStatus>,
    dashboard: Option<Arc<DashboardHandle>>,
) -> Result<()> {
    std::fs::create_dir_all(&cfg.sync_dir)
        .with_context(|| format!("Failed to create sync dir {}", cfg.sync_dir.display()))?;

    let secret_key = cfg.load_or_create_device_secret()?;
    let room_auth_key = derive_room_auth_key(&cfg.normalized_key);
    let state_path = state_file_path()?;
    let peers_path = peers_file_path()?;
    let snapshots_path = peer_snapshots_file_path()?;
    let permissions_path = permissions_file_path()?;

    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(secret_key)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .context("Failed to bind iroh P2P endpoint")?;

    // Enable mDNS LAN discovery (best-effort; falls back cleanly if blocked).
    let _mdns = match MdnsAddressLookup::builder().build(endpoint.id()) {
        Ok(mdns) => {
            if let Ok(al) = endpoint.address_lookup() {
                al.add(mdns.clone());
            }
            Some(mdns)
        }
        Err(e) => {
            eprintln!("[mdns] Local LAN discovery unavailable: {e}");
            None
        }
    };

    let self_id = endpoint.id().to_string();
    let peer_store = PeerStore::load_from_path(&peers_path, &cfg, &self_id)?;
    let initial_peers = peer_store.peers.len();

    let ctx = Arc::new(NodeCtx {
        cfg: cfg.clone(),
        self_id: self_id.clone(),
        room_auth_key,
        state_path,
        peers_path,
        snapshots_path,
        permissions_path,
        sync_lock: Mutex::new(()),
        peers: Mutex::new(peer_store),
        active_peers: Arc::new(StdMutex::new(HashSet::new())),
        dashboard,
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
        available_update: None,
    });

    endpoint.online().await;

    let _ = status_tx.send(EngineStatus {
        endpoint_id: self_id.clone(),
        connected_peers: 0,
        known_peers: initial_peers,
        last_sync: None,
        paused: false,
        state_label: "Online — várakozás társgépre".to_string(),
        available_update: None,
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
                match handle_incoming_connection(incoming, &ctx_cloned, &status_cloned).await {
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
            let ignore = IgnoreRules::load(&watch_ctx.cfg.sync_dir);
            let relevant = event.paths.iter().any(|p| {
                p.strip_prefix(&watch_ctx.cfg.sync_dir)
                    .ok()
                    .map(|rel| !ignore.matches(&rel.to_string_lossy().replace('\\', "/")))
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
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut update_interval = tokio::time::interval(Duration::from_secs(4 * 3600));
    update_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut paused = false;
    let mut last_wall = std::time::SystemTime::now();
    let wake_threshold = Duration::from_secs(cfg.sync_interval_secs.saturating_mul(2).max(45));

    if let Some(dash) = ctx.dashboard.clone() {
        let upd_tx = dash.cmd_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(8)).await;
            let _ = upd_tx.send(EngineCommand::CheckUpdates).await;
        });
    }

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
                    Some(EngineCommand::CheckUpdates) => {
                        spawn_update_check(ctx.cfg.update_repo.clone(), ctx.dashboard.clone(), status_tx.clone());
                    }
                    Some(EngineCommand::Shutdown) | None => {
                        break;
                    }
                }
            }
            Some(_) = watch_rx.recv() => {
                tokio::time::sleep(Duration::from_millis(800)).await;
                while watch_rx.try_recv().is_ok() {}
                if !paused {
                    run_sync_round(&endpoint, &ctx, &status_tx).await;
                }
            }
            _ = interval.tick() => {
                let now_wall = std::time::SystemTime::now();
                let wall_elapsed = now_wall.duration_since(last_wall).unwrap_or_default();
                last_wall = now_wall;
                if wall_elapsed > wake_threshold {
                    crate::config::append_log_line("Rendszer ébredés észlelve — hálózat és P2P újracsatlakozás…");
                    let _ = tokio::time::timeout(Duration::from_secs(5), endpoint.online()).await;
                    spawn_update_check(ctx.cfg.update_repo.clone(), ctx.dashboard.clone(), status_tx.clone());
                }
                if !paused {
                    run_sync_round(&endpoint, &ctx, &status_tx).await;
                }
            }
            _ = update_interval.tick() => {
                spawn_update_check(ctx.cfg.update_repo.clone(), ctx.dashboard.clone(), status_tx.clone());
            }
        }
    }

    drop(watcher);
    accept_handle.abort();
    endpoint.close().await;
    Ok(())
}

fn spawn_update_check(
    repo: String,
    dashboard: Option<Arc<DashboardHandle>>,
    status_tx: watch::Sender<EngineStatus>,
) {
    tokio::spawn(async move {
        let upd = check_updates_status(&repo).await;
        let available = if upd.update_available {
            upd.latest_version.clone()
        } else {
            None
        };
        if let Some(dash) = dashboard {
            *dash.updater.write().await = upd;
        }
        status_tx.send_modify(|st| {
            st.available_update = available;
        });
    });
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

        let Some(_peer_guard) = ctx.try_acquire_peer(peer_str) else {
            // An incoming or previous sync session with this peer is already in progress (e.g. multi-GB transfer).
            reachable += 1;
            continue;
        };

        match run_outgoing_session(endpoint, peer_id, peer_id, ctx, status_tx).await {
            Ok(_changed) => {
                reachable += 1;
            }
            Err(e) => {
                drop(_peer_guard);
                ctx.mark_peer_offline(peer_str).await;
                eprintln!(
                    "[sync] Peer {} unreachable/error: {e:#}",
                    &peer_str[..8.min(peer_str.len())]
                );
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

fn filter_for_peer<V: Clone>(
    map: &BTreeMap<String, V>,
    perms: &FolderPermissions,
    peer_id: &str,
) -> BTreeMap<String, V> {
    map.iter()
        .filter(|(path, _)| !should_ignore(path) && perms.can_peer_read(path, peer_id))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn filter_remote_for_pull<V: Clone>(
    map: &BTreeMap<String, V>,
    perms: &FolderPermissions,
    peer_id: &str,
) -> BTreeMap<String, V> {
    map.iter()
        .filter(|(path, _)| {
            !should_ignore(path)
                && !perms.is_local_only(path)
                && perms.can_peer_write(path, peer_id)
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn disk_modified_ms(path: &Path, fallback: u64) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(fallback)
}

#[allow(clippy::too_many_arguments)]
async fn try_instant_local_sync(
    ctx: &NodeCtx,
    target_path: &str,
    expected_size: u64,
    expected_sha256: &str,
    remote_modified_ms: u64,
    remote_updated_at_ms: u64,
    local_state: &mut SyncState,
    trash_map: &BTreeMap<String, u64>,
    moved_from_trash: &mut HashSet<String>,
    hash_demand_count: usize,
) -> Result<Option<EntryState>> {
    let target_disk = safe_join(&ctx.cfg.sync_dir, target_path)?;

    // 1. Move or copy directly from a pending trash source (zero-byte folder/file rename).
    let trash_candidate: Option<(String, u64, PathBuf, u64)> =
        trash_map.iter().find_map(|(old_p, del_ts)| {
            if moved_from_trash.contains(old_p) {
                return None;
            }
            match local_state.entries.get(old_p) {
                Some(EntryState::Present {
                    size,
                    modified_ms,
                    sha256,
                    ..
                }) if *size == expected_size && sha256 == expected_sha256 => {
                    let old_disk = safe_join(&ctx.cfg.sync_dir, old_p).ok()?;
                    let len = std::fs::metadata(&old_disk).ok()?.len();
                    if len == expected_size {
                        Some((old_p.clone(), *del_ts, old_disk, *modified_ms))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        });

    if let Some((old_path, del_ts, old_disk, stored_mod_ms)) = trash_candidate {
        let tgt = target_disk.clone();
        let src = old_disk.clone();
        let exp_hash = expected_sha256.to_string();
        let do_rename = hash_demand_count <= 1;
        let ok = tokio::task::spawn_blocking(move || -> Result<bool> {
            if disk_modified_ms(&src, 0) != stored_mod_ms && hash_file(&src)? != exp_hash {
                return Ok(false);
            }
            if let Some(parent) = tgt.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if do_rename {
                std::fs::rename(&src, &tgt)?;
            } else {
                std::fs::copy(&src, &tgt)?;
            }
            Ok(true)
        })
        .await??;
        if ok {
            if do_rename {
                moved_from_trash.insert(old_path.clone());
                local_state
                    .entries
                    .insert(old_path.clone(), EntryState::Deleted { deleted_at_ms: del_ts });
                local_state.last_synced_hashes.remove(&old_path);
            }
            println!("[sync] Instant local move (0 B network): {old_path} -> {target_path}");
            return Ok(Some(EntryState::Present {
                size: expected_size,
                modified_ms: disk_modified_ms(&target_disk, remote_modified_ms),
                sha256: expected_sha256.to_string(),
                updated_at_ms: remote_updated_at_ms,
            }));
        }
    }

    // 2. Finalize an already-complete `.part` file from `.filepass-partial/`.
    let part_path = partial_file_path(&ctx.cfg.sync_dir, expected_sha256);
    if let Ok(meta) = std::fs::metadata(&part_path)
        && meta.len() == expected_size
    {
        let p_src = part_path.clone();
        let tgt = target_disk.clone();
        let exp_hash = expected_sha256.to_string();
        let ok = tokio::task::spawn_blocking(move || -> Result<bool> {
            if hash_file(&p_src)? != exp_hash {
                return Ok(false);
            }
            if let Some(parent) = tgt.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::rename(&p_src, &tgt)?;
            Ok(true)
        })
        .await??;
        if ok {
            println!("[sync] Finalized complete partial download: {target_path}");
            return Ok(Some(EntryState::Present {
                size: expected_size,
                modified_ms: disk_modified_ms(&target_disk, remote_modified_ms),
                sha256: expected_sha256.to_string(),
                updated_at_ms: remote_updated_at_ms,
            }));
        }
    }

    // 3. Copy locally from another identical Present file.
    let present_candidate: Option<(PathBuf, u64)> =
        local_state.entries.iter().find_map(|(other_p, st)| {
            if other_p == target_path {
                return None;
            }
            match st {
                EntryState::Present {
                    size,
                    modified_ms,
                    sha256,
                    ..
                } if *size == expected_size && sha256 == expected_sha256 => {
                    let other_disk = safe_join(&ctx.cfg.sync_dir, other_p).ok()?;
                    let len = std::fs::metadata(&other_disk).ok()?.len();
                    if len == expected_size {
                        Some((other_disk, *modified_ms))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        });

    if let Some((src_disk, stored_mod_ms)) = present_candidate {
        let tgt = target_disk.clone();
        let exp_hash = expected_sha256.to_string();
        let ok = tokio::task::spawn_blocking(move || -> Result<bool> {
            if disk_modified_ms(&src_disk, 0) != stored_mod_ms && hash_file(&src_disk)? != exp_hash {
                return Ok(false);
            }
            if let Some(parent) = tgt.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&src_disk, &tgt)?;
            Ok(true)
        })
        .await??;
        if ok {
            println!("[sync] Local deduplicated copy (0 B network): {target_path}");
            return Ok(Some(EntryState::Present {
                size: expected_size,
                modified_ms: disk_modified_ms(&target_disk, remote_modified_ms),
                sha256: expected_sha256.to_string(),
                updated_at_ms: remote_updated_at_ms,
            }));
        }
    }

    // 4. Recover from `.filepass-trash/` by content hash.
    let sync_dir = ctx.cfg.sync_dir.clone();
    let exp_hash = expected_sha256.to_string();
    let tgt = target_disk.clone();
    let ok = tokio::task::spawn_blocking(move || -> Result<bool> {
        let Some(trash_src) = find_trashed_file_by_hash(&sync_dir, expected_size, &exp_hash) else {
            return Ok(false);
        };
        if let Some(parent) = tgt.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&trash_src, &tgt)?;
        Ok(true)
    })
    .await??;
    if ok {
        println!("[sync] Local recovery from trash cache (0 B network): {target_path}");
        return Ok(Some(EntryState::Present {
            size: expected_size,
            modified_ms: disk_modified_ms(&target_disk, remote_modified_ms),
            sha256: expected_sha256.to_string(),
            updated_at_ms: remote_updated_at_ms,
        }));
    }

    Ok(None)
}

#[allow(clippy::too_many_arguments)]
async fn apply_pull_phase(
    ctx: &NodeCtx,
    remote_id: &str,
    peer_name: &str,
    peer_supports_resume: bool,
    perms: &FolderPermissions,
    send: &mut iroh::endpoint::SendStream,
    recv: &mut iroh::endpoint::RecvStream,
    local_state: &mut SyncState,
    remote_state: &SyncState,
) -> Result<bool> {
    let prev_clock = local_state.logical_clock_ms;
    let filtered_remote = SyncState {
        entries: filter_remote_for_pull(&remote_state.entries, perms, remote_id),
        dirs: filter_remote_for_pull(&remote_state.dirs, perms, remote_id),
        last_synced_hashes: BTreeMap::new(),
        logical_clock_ms: 0,
    };
    local_state.observe_timestamp(filtered_remote.max_timestamp());
    let mut plan = compute_sync_plan(local_state, &filtered_remote);
    let conflict_set: BTreeSet<String> = plan.conflict_files.iter().cloned().collect();
    let mut changed = false;

    for (path, deleted_at_ms) in plan.adopt_tombstones {
        local_state
            .entries
            .insert(path.clone(), EntryState::Deleted { deleted_at_ms });
        local_state.last_synced_hashes.remove(&path);
        changed = true;
    }

    for (dir, deleted_at_ms) in plan.adopt_dir_tombstones {
        local_state
            .dirs
            .insert(dir, DirState::Deleted { deleted_at_ms });
        changed = true;
    }

    plan.create_dirs.sort_by(|a, b| {
        a.matches('/')
            .count()
            .cmp(&b.matches('/').count())
            .then_with(|| a.cmp(b))
    });
    for dir in plan.create_dirs {
        let disk_dir = safe_join(&ctx.cfg.sync_dir, &dir)?;
        ctx.mark_internal_write();
        std::fs::create_dir_all(&disk_dir)?;
        let updated_at_ms = match filtered_remote.dirs.get(&dir) {
            Some(DirState::Present { updated_at_ms }) => *updated_at_ms,
            _ => now_unix_ms(),
        };
        local_state
            .dirs
            .insert(dir, DirState::Present { updated_at_ms });
        changed = true;
    }

    let trash_map: BTreeMap<String, u64> = plan.trash_files.iter().cloned().collect();
    let mut moved_from_trash: HashSet<String> = HashSet::new();

    let mut pull_hash_counts: BTreeMap<String, usize> = BTreeMap::new();
    for path in &plan.pull_files {
        if let Some(EntryState::Present { sha256, .. }) = filtered_remote.entries.get(path) {
            *pull_hash_counts.entry(sha256.clone()).or_insert(0) += 1;
        }
    }

    for path in plan.pull_files {
        if conflict_set.contains(&path) {
            ctx.mark_internal_write();
            match save_conflict_copy(&ctx.cfg.sync_dir, &path, &ctx.cfg.device_name) {
                Ok(copy_path) => {
                    println!("[conflict] Saved local edit before overwrite: {}", copy_path.display());
                }
                Err(e) => {
                    eprintln!("[conflict] Could not save conflict copy for {path}: {e:#}");
                }
            }
        }

        let remote_meta = match filtered_remote.entries.get(&path) {
            Some(EntryState::Present {
                size,
                modified_ms,
                sha256,
                updated_at_ms,
            }) => Some((*size, *modified_ms, sha256.clone(), *updated_at_ms)),
            _ => None,
        };

        if let Some((r_size, r_mod, ref r_hash, r_upd)) = remote_meta {
            ctx.mark_internal_write();
            let demand = pull_hash_counts.get(r_hash).copied().unwrap_or(1);
            if let Some(new_entry) = try_instant_local_sync(
                ctx,
                &path,
                r_size,
                r_hash,
                r_mod,
                r_upd,
                local_state,
                &trash_map,
                &mut moved_from_trash,
                demand,
            )
            .await?
            {
                local_state
                    .last_synced_hashes
                    .insert(path.clone(), r_hash.clone());
                local_state.entries.insert(path.clone(), new_entry);
                changed = true;
                continue;
            }
        }

        let req_msg = match (peer_supports_resume, &remote_meta) {
            (true, Some((r_size, _, r_hash, _))) => {
                let offset = existing_partial_offset(&ctx.cfg.sync_dir, r_hash, *r_size).unwrap_or(0);
                ControlMsg::RequestFileFrom {
                    path: path.clone(),
                    offset,
                    expected_sha256: r_hash.clone(),
                }
            }
            _ => ControlMsg::RequestFile { path: path.clone() },
        };
        send_control(send, &req_msg).await?;
        ctx.mark_internal_write();
        if let Some(new_entry) = recv_file_stream(
            recv,
            &ctx.cfg.sync_dir,
            &path,
            peer_name,
            ctx.progress_slot(),
        )
        .await?
        {
            ctx.mark_internal_write();
            if let EntryState::Present { ref sha256, .. } = new_entry {
                local_state
                    .last_synced_hashes
                    .insert(path.clone(), sha256.clone());
            }
            local_state.entries.insert(path.clone(), new_entry);
            println!("[sync] Synced file from peer: {path}");
            changed = true;
        }
    }

    for (path, deleted_at_ms) in plan.trash_files {
        if moved_from_trash.contains(&path) {
            continue;
        }
        ctx.mark_internal_write();
        if let Err(e) = move_to_trash(&ctx.cfg.sync_dir, &path) {
            eprintln!("[trash] Could not move {path} to trash: {e:#}");
            continue;
        }
        local_state
            .entries
            .insert(path.clone(), EntryState::Deleted { deleted_at_ms });
        local_state.last_synced_hashes.remove(&path);
        println!("[sync] Moved deleted file to trash: {path}");
        changed = true;
    }

    plan.remove_dirs.sort_by(|a, b| {
        b.0.matches('/')
            .count()
            .cmp(&a.0.matches('/').count())
            .then_with(|| b.0.len().cmp(&a.0.len()))
    });
    for (dir, deleted_at_ms) in plan.remove_dirs {
        ctx.mark_internal_write();
        match remove_empty_dir_safely(&ctx.cfg.sync_dir, &dir) {
            Ok(true) => {
                local_state
                    .dirs
                    .insert(dir, DirState::Deleted { deleted_at_ms });
                changed = true;
            }
            Ok(false) => {}
            Err(e) => {
                eprintln!("[sync] Could not remove empty folder {dir}: {e:#}");
            }
        }
    }

    for (path, entry) in &local_state.entries {
        if should_ignore(path) || perms.is_local_only(path) {
            continue;
        }
        if let (
            EntryState::Present { sha256: l_hash, .. },
            Some(EntryState::Present { sha256: r_hash, .. }),
        ) = (entry, filtered_remote.entries.get(path))
            && l_hash == r_hash
        {
            local_state
                .last_synced_hashes
                .insert(path.clone(), l_hash.clone());
        }
    }

    if changed || local_state.logical_clock_ms > prev_clock {
        local_state.save(&ctx.state_path)?;
        ctx.publish_local_state(local_state).await;
    }
    send_control(send, &ControlMsg::PhaseDone).await?;
    Ok(changed)
}

async fn serve_pull_phase(
    ctx: &NodeCtx,
    remote_id: &str,
    peer_name: &str,
    perms: &FolderPermissions,
    send: &mut iroh::endpoint::SendStream,
    recv: &mut iroh::endpoint::RecvStream,
    local_state: &SyncState,
    remote_manifest: &mut BTreeMap<String, EntryState>,
) -> Result<()> {
    loop {
        match recv_control(recv).await? {
            ControlMsg::RequestFile { path } => {
                if !perms.can_peer_read(&path, remote_id) || should_ignore(&path) {
                    send_control(send, &ControlMsg::FileNotFound { path }).await?;
                    continue;
                }
                match local_state.entries.get(&path) {
                    Some(entry) => {
                        send_file_stream(
                            send,
                            &ctx.cfg.sync_dir,
                            &path,
                            entry,
                            0,
                            None,
                            peer_name,
                            ctx.progress_slot(),
                        )
                        .await?;
                        remote_manifest.insert(path, entry.clone());
                    }
                    None => {
                        send_control(send, &ControlMsg::FileNotFound { path }).await?;
                    }
                }
            }
            ControlMsg::RequestFileFrom {
                path,
                offset,
                expected_sha256,
            } => {
                if !perms.can_peer_read(&path, remote_id) || should_ignore(&path) {
                    send_control(send, &ControlMsg::FileNotFound { path }).await?;
                    continue;
                }
                match local_state.entries.get(&path) {
                    Some(entry) => {
                        send_file_stream(
                            send,
                            &ctx.cfg.sync_dir,
                            &path,
                            entry,
                            offset,
                            Some(&expected_sha256),
                            peer_name,
                            ctx.progress_slot(),
                        )
                        .await?;
                        remote_manifest.insert(path, entry.clone());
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
    status_tx: &watch::Sender<EngineStatus>,
) -> Result<bool> {
    let conn = tokio::time::timeout(Duration::from_secs(15), endpoint.connect(remote_addr, ALPN))
        .await
        .map_err(|_| anyhow::anyhow!("Connect timeout (15s)"))??;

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
            capabilities: LOCAL_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
        },
    )
    .await?;

    let (peer_device_name, nonce_s, peer_mac, remote_peers, peer_caps) = match recv_control(&mut recv).await? {
        ControlMsg::HelloAck {
            device_name,
            nonce,
            auth_mac,
            known_peers,
            capabilities,
        } => (device_name, nonce, auth_mac, known_peers, capabilities),
        ControlMsg::Error { message } => bail!("Peer rejected connection: {message}"),
        other => bail!("Expected HelloAck, got {other:?}"),
    };
    let peer_supports_resume = peer_caps.iter().any(|c| c == "resume-v1");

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

    let conn_kind = classify_connection_kind(&conn);
    ctx.mark_peer_online(&remote_id_str, &peer_device_name, &conn_kind)
        .await;
    status_tx.send_modify(|st| {
        st.connected_peers = st.connected_peers.max(1);
        if !st.paused {
            st.state_label = "Online — szinkronizálás…".to_string();
        }
    });

    let _lock = ctx.sync_lock.lock().await;
    let mut local_state = ctx.reconcile_and_load_state().await?;
    let perms = ctx.current_permissions().await;
    let outgoing_entries = filter_for_peer(&local_state.entries, &perms, &remote_id_str);
    let outgoing_dirs = filter_for_peer(&local_state.dirs, &perms, &remote_id_str);
    let outgoing_scopes = perms.scopes_for_peer(&ctx.self_id, &remote_id_str);
    let outgoing_scope_updates = perms.scope_updates_for_peer(&ctx.self_id, &remote_id_str);

    send_control(
        &mut send,
        &ControlMsg::Manifest {
            entries: outgoing_entries,
            dirs: outgoing_dirs,
            folder_scopes: outgoing_scopes,
            folder_scope_updates: outgoing_scope_updates,
        },
    )
    .await?;

    let (mut remote_entries, remote_dirs, remote_scopes, remote_scope_updates) =
        match recv_control(&mut recv).await? {
            ControlMsg::Manifest {
                entries,
                dirs,
                folder_scopes,
                folder_scope_updates,
            } => (entries, dirs, folder_scopes, folder_scope_updates),
            other => bail!("Expected Manifest, got {other:?}"),
        };
    ctx.adopt_folder_scope_updates(&remote_scopes, &remote_scope_updates)
        .await;
    let perms = ctx.current_permissions().await;
    let remote_state = SyncState {
        entries: remote_entries.clone(),
        dirs: remote_dirs,
        last_synced_hashes: BTreeMap::new(),
        logical_clock_ms: 0,
    };

    let changed = apply_pull_phase(
        ctx,
        &remote_id_str,
        &peer_device_name,
        peer_supports_resume,
        &perms,
        &mut send,
        &mut recv,
        &mut local_state,
        &remote_state,
    )
    .await?;
    serve_pull_phase(
        ctx,
        &remote_id_str,
        &peer_device_name,
        &perms,
        &mut send,
        &mut recv,
        &local_state,
        &mut remote_entries,
    )
    .await?;

    let conn_kind = classify_connection_kind(&conn);
    ctx.record_peer_snapshot(&remote_id_str, &peer_device_name, &conn_kind, remote_entries)
        .await;

    let _ = send.finish();
    conn.close(0u32.into(), b"done");
    Ok(changed)
}

async fn handle_incoming_connection(
    incoming: iroh::endpoint::Incoming,
    ctx: &NodeCtx,
    status_tx: &watch::Sender<EngineStatus>,
) -> Result<bool> {
    let conn = incoming.await?;
    let remote_id_str = conn.remote_id().to_string();
    let (mut send, mut recv) = conn.accept_bi().await?;

    let (protocol_version, peer_device_name, nonce_c, peer_mac, remote_peers, peer_caps) =
        match recv_control(&mut recv).await? {
            ControlMsg::Hello {
                protocol_version,
                device_name,
                nonce,
                auth_mac,
                known_peers,
                capabilities,
            } => (
                protocol_version,
                device_name,
                nonce,
                auth_mac,
                known_peers,
                capabilities,
            ),
            other => bail!("Expected Hello, got {other:?}"),
        };
    let peer_supports_resume = peer_caps.iter().any(|c| c == "resume-v1");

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

    let Some(_peer_guard) = ctx.try_acquire_peer(&remote_id_str) else {
        let _ = send_control(
            &mut send,
            &ControlMsg::Error {
                message: "Sync session already active with this peer".to_string(),
            },
        )
        .await;
        return Ok(false);
    };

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
            capabilities: LOCAL_CAPABILITIES.iter().map(|s| (*s).to_string()).collect(),
        },
    )
    .await?;

    let conn_kind = classify_connection_kind(&conn);
    ctx.mark_peer_online(&remote_id_str, &peer_device_name, &conn_kind)
        .await;
    status_tx.send_modify(|st| {
        st.connected_peers = st.connected_peers.max(1);
        if !st.paused {
            st.state_label = "Online — szinkronizálás…".to_string();
        }
    });

    let _lock = ctx.sync_lock.lock().await;
    let mut local_state = ctx.reconcile_and_load_state().await?;

    let (mut remote_entries, remote_dirs, remote_scopes, remote_scope_updates) =
        match recv_control(&mut recv).await? {
            ControlMsg::Manifest {
                entries,
                dirs,
                folder_scopes,
                folder_scope_updates,
            } => (entries, dirs, folder_scopes, folder_scope_updates),
            other => bail!("Expected Manifest, got {other:?}"),
        };
    ctx.adopt_folder_scope_updates(&remote_scopes, &remote_scope_updates)
        .await;
    let perms = ctx.current_permissions().await;
    let remote_state = SyncState {
        entries: remote_entries.clone(),
        dirs: remote_dirs,
        last_synced_hashes: BTreeMap::new(),
        logical_clock_ms: 0,
    };

    let outgoing_entries = filter_for_peer(&local_state.entries, &perms, &remote_id_str);
    let outgoing_dirs = filter_for_peer(&local_state.dirs, &perms, &remote_id_str);
    let outgoing_scopes = perms.scopes_for_peer(&ctx.self_id, &remote_id_str);
    let outgoing_scope_updates = perms.scope_updates_for_peer(&ctx.self_id, &remote_id_str);
    send_control(
        &mut send,
        &ControlMsg::Manifest {
            entries: outgoing_entries,
            dirs: outgoing_dirs,
            folder_scopes: outgoing_scopes,
            folder_scope_updates: outgoing_scope_updates,
        },
    )
    .await?;

    serve_pull_phase(
        ctx,
        &remote_id_str,
        &peer_device_name,
        &perms,
        &mut send,
        &mut recv,
        &local_state,
        &mut remote_entries,
    )
    .await?;
    let changed = apply_pull_phase(
        ctx,
        &remote_id_str,
        &peer_device_name,
        peer_supports_resume,
        &perms,
        &mut send,
        &mut recv,
        &mut local_state,
        &remote_state,
    )
    .await?;

    let conn_kind = classify_connection_kind(&conn);
    ctx.record_peer_snapshot(&remote_id_str, &peer_device_name, &conn_kind, remote_entries)
        .await;

    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(2), recv.read_to_end(16)).await;
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthMode, derive_host_secret_key, generate_sync_key, normalize_key};
    use crate::config::Role;
    use crate::state::{TRASH_DIR_NAME, list_trash_items};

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
            update_repo: "skillpass-id/filepass".to_string(),
        };
        std::fs::create_dir_all(&cfg.sync_dir).unwrap();
        let state_path = dir.join("state.json");
        let peers_path = dir.join("peers.json");
        let snapshots_path = dir.join("peer_snapshots.json");
        let permissions_path = dir.join("permissions.json");
        let peer_store = PeerStore::load_from_path(&peers_path, &cfg, &self_id).unwrap();
        Arc::new(NodeCtx {
            cfg,
            self_id,
            room_auth_key: derive_room_auth_key(&norm),
            state_path,
            peers_path,
            snapshots_path,
            permissions_path,
            sync_lock: Mutex::new(()),
            peers: Mutex::new(peer_store),
            active_peers: Arc::new(StdMutex::new(HashSet::new())),
            dashboard: None,
            suppress_watch_until: StdMutex::new(None),
        })
    }

    fn dummy_status_tx() -> watch::Sender<EngineStatus> {
        let (tx, _) = watch::channel(EngineStatus {
            endpoint_id: String::new(),
            connected_peers: 0,
            known_peers: 0,
            last_sync: None,
            paused: false,
            state_label: "test".into(),
            available_update: None,
        });
        tx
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

        let st_tx = dummy_status_tx();
        let accept_a = ep_a.clone();
        let accept_ctx = Arc::clone(&ctx_a);
        let accept_st = st_tx.clone();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                if let Some(incoming) = accept_a.accept().await {
                    let c = Arc::clone(&accept_ctx);
                    let st = accept_st.clone();
                    tokio::spawn(async move {
                        let _ = handle_incoming_connection(incoming, &c, &st).await;
                    });
                }
            }
        });

        run_outgoing_session(&ep_b, ep_a.addr(), ep_a.id(), &ctx_b, &st_tx)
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

        tokio::time::sleep(Duration::from_millis(20)).await;
        std::fs::remove_file(ctx_b.cfg.sync_dir.join("from_a.txt")).unwrap();
        run_outgoing_session(&ep_b, ep_a.addr(), ep_a.id(), &ctx_b, &st_tx)
            .await
            .unwrap();

        assert!(!ctx_a.cfg.sync_dir.join("from_a.txt").exists());
        assert!(ctx_a.cfg.sync_dir.join(TRASH_DIR_NAME).exists());

        let wrong_res = run_outgoing_session(&ep_c, ep_a.addr(), ep_a.id(), &ctx_c, &st_tx).await;
        assert!(wrong_res.is_err());

        server.abort();
        ep_a.close().await;
        ep_b.close().await;
        ep_c.close().await;
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn e2e_permissions_keep_local_folder_isolated() {
        let base = std::env::temp_dir().join(format!("filepass_perm_{}", now_unix_ms()));
        let dir_a = base.join("node_a");
        let dir_b = base.join("node_b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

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

        let ctx_a = test_ctx(dir_a, &key, Role::Host, ep_a.id().to_string());
        let ctx_b = test_ctx(dir_b, &key, Role::Peer, ep_b.id().to_string());

        let mut perms_a = FolderPermissions::default();
        perms_a.set_rule("privat", FolderVisibility::LocalOnly);
        perms_a.save(&ctx_a.permissions_path).unwrap();

        std::fs::create_dir_all(ctx_a.cfg.sync_dir.join("privat")).unwrap();
        std::fs::write(ctx_a.cfg.sync_dir.join("privat/secret.txt"), b"only-a").unwrap();
        std::fs::write(ctx_a.cfg.sync_dir.join("public.txt"), b"everyone").unwrap();

        let st_tx = dummy_status_tx();
        let accept_a = ep_a.clone();
        let accept_ctx = Arc::clone(&ctx_a);
        let accept_st = st_tx.clone();
        let server = tokio::spawn(async move {
            if let Some(incoming) = accept_a.accept().await {
                let _ = handle_incoming_connection(incoming, &accept_ctx, &accept_st).await;
            }
        });

        run_outgoing_session(&ep_b, ep_a.addr(), ep_a.id(), &ctx_b, &st_tx)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(ctx_b.cfg.sync_dir.join("public.txt")).unwrap(),
            b"everyone"
        );
        assert!(!ctx_b.cfg.sync_dir.join("privat/secret.txt").exists());

        server.abort();
        ep_a.close().await;
        ep_b.close().await;
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn e2e_resumable_large_file_transfer() {
        let base = std::env::temp_dir().join(format!("filepass_resume_{}", now_unix_ms()));
        let dir_a = base.join("node_a");
        let dir_b = base.join("node_b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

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

        let ctx_a = test_ctx(dir_a, &key, Role::Host, ep_a.id().to_string());
        let ctx_b = test_ctx(dir_b, &key, Role::Peer, ep_b.id().to_string());

        // ~1.5 MiB deterministic payload so multiple 256 KiB chunks are exercised.
        let mut payload = vec![0u8; 1_572_864];
        for (i, b) in payload.iter_mut().enumerate() {
            *b = ((i * 31 + 7) % 251) as u8;
        }
        let file_a = ctx_a.cfg.sync_dir.join("large_video.bin");
        std::fs::write(&file_a, &payload).unwrap();
        let expected_hash = hash_file(&file_a).unwrap();

        // Pre-seed B's .filepass-partial/<sha256>.part with first ~600 KiB to simulate crash mid-stream.
        let part_path = partial_file_path(&ctx_b.cfg.sync_dir, &expected_hash);
        std::fs::create_dir_all(part_path.parent().unwrap()).unwrap();
        std::fs::write(&part_path, &payload[..600_000]).unwrap();
        assert_eq!(
            existing_partial_offset(&ctx_b.cfg.sync_dir, &expected_hash, payload.len() as u64),
            Some(600_000)
        );

        let st_tx = dummy_status_tx();
        let accept_a = ep_a.clone();
        let accept_ctx = Arc::clone(&ctx_a);
        let accept_st = st_tx.clone();
        let server = tokio::spawn(async move {
            if let Some(incoming) = accept_a.accept().await {
                let _ = handle_incoming_connection(incoming, &accept_ctx, &accept_st).await;
            }
        });

        run_outgoing_session(&ep_b, ep_a.addr(), ep_a.id(), &ctx_b, &st_tx)
            .await
            .unwrap();

        let file_b = ctx_b.cfg.sync_dir.join("large_video.bin");
        assert!(file_b.exists());
        assert_eq!(hash_file(&file_b).unwrap(), expected_hash);
        assert!(!part_path.exists(), ".part should be renamed to target upon completion");

        server.abort();
        ep_a.close().await;
        ep_b.close().await;
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn e2e_folder_rename_and_empty_dir_sync() {
        let base = std::env::temp_dir().join(format!("filepass_rename_{}", now_unix_ms()));
        let dir_a = base.join("node_a");
        let dir_b = base.join("node_b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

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

        let ctx_a = test_ctx(dir_a, &key, Role::Host, ep_a.id().to_string());
        let ctx_b = test_ctx(dir_b, &key, Role::Peer, ep_b.id().to_string());

        std::fs::create_dir_all(ctx_a.cfg.sync_dir.join("old_folder")).unwrap();
        std::fs::write(ctx_a.cfg.sync_dir.join("old_folder/big.bin"), b"rename-me-payload").unwrap();
        std::fs::create_dir_all(ctx_a.cfg.sync_dir.join("empty_shared")).unwrap();

        let st_tx = dummy_status_tx();
        let accept_a = ep_a.clone();
        let accept_ctx = Arc::clone(&ctx_a);
        let accept_st = st_tx.clone();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                if let Some(incoming) = accept_a.accept().await {
                    let c = Arc::clone(&accept_ctx);
                    let st = accept_st.clone();
                    tokio::spawn(async move {
                        let _ = handle_incoming_connection(incoming, &c, &st).await;
                    });
                }
            }
        });

        run_outgoing_session(&ep_b, ep_a.addr(), ep_a.id(), &ctx_b, &st_tx)
            .await
            .unwrap();
        assert!(ctx_b.cfg.sync_dir.join("old_folder/big.bin").exists());
        assert!(ctx_b.cfg.sync_dir.join("empty_shared").is_dir());

        // Rename folder on A and add another empty folder.
        tokio::time::sleep(Duration::from_millis(20)).await;
        std::fs::rename(
            ctx_a.cfg.sync_dir.join("old_folder"),
            ctx_a.cfg.sync_dir.join("renamed_folder"),
        )
        .unwrap();
        std::fs::create_dir_all(ctx_a.cfg.sync_dir.join("another_empty")).unwrap();

        run_outgoing_session(&ep_b, ep_a.addr(), ep_a.id(), &ctx_b, &st_tx)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(ctx_b.cfg.sync_dir.join("renamed_folder/big.bin")).unwrap(),
            b"rename-me-payload"
        );
        assert!(!ctx_b.cfg.sync_dir.join("old_folder").exists());
        assert!(ctx_b.cfg.sync_dir.join("another_empty").is_dir());
        assert!(
            list_trash_items(&ctx_b.cfg.sync_dir).unwrap().is_empty(),
            "Local move should rename big.bin in place without trashing it"
        );

        server.abort();
        ep_a.close().await;
        ep_b.close().await;
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn e2e_one_on_one_peer_folder_stays_private_from_third_peer() {
        let base = std::env::temp_dir().join(format!("filepass_1on1_{}", now_unix_ms()));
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
        let ctx_c = test_ctx(dir_c, &key, Role::Peer, ep_c.id().to_string());

        let mut perms_a = FolderPermissions::default();
        perms_a.set_rule(
            "Csere - B",
            FolderVisibility::SelectedPeers {
                allowed_peers: vec![ep_b.id().to_string()],
                read_only_peers: vec![],
            },
        );
        perms_a.save(&ctx_a.permissions_path).unwrap();

        std::fs::create_dir_all(ctx_a.cfg.sync_dir.join("Csere - B")).unwrap();
        std::fs::write(ctx_a.cfg.sync_dir.join("Csere - B/secret.txt"), b"only-a-and-b").unwrap();
        std::fs::write(ctx_a.cfg.sync_dir.join("public.txt"), b"for-all").unwrap();

        let st_tx = dummy_status_tx();
        let accept_a = ep_a.clone();
        let accept_ctx_a = Arc::clone(&ctx_a);
        let accept_st_a = st_tx.clone();
        let server_a = tokio::spawn(async move {
            for _ in 0..2 {
                if let Some(incoming) = accept_a.accept().await {
                    let c = Arc::clone(&accept_ctx_a);
                    let st = accept_st_a.clone();
                    tokio::spawn(async move {
                        let _ = handle_incoming_connection(incoming, &c, &st).await;
                    });
                }
            }
        });

        let accept_b = ep_b.clone();
        let accept_ctx_b = Arc::clone(&ctx_b);
        let accept_st_b = st_tx.clone();
        let server_b = tokio::spawn(async move {
            if let Some(incoming) = accept_b.accept().await {
                let _ = handle_incoming_connection(incoming, &accept_ctx_b, &accept_st_b).await;
            }
        });

        // A <-> B sync: B receives Csere - B and adopts the 1-on-1 scope rule locally.
        run_outgoing_session(&ep_b, ep_a.addr(), ep_a.id(), &ctx_b, &st_tx)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(ctx_b.cfg.sync_dir.join("Csere - B/secret.txt")).unwrap(),
            b"only-a-and-b"
        );
        let perms_b = FolderPermissions::load(&ctx_b.permissions_path).unwrap();
        assert!(!perms_b.can_peer_read("Csere - B/secret.txt", &ep_c.id().to_string()));
        assert!(perms_b.can_peer_read("Csere - B/secret.txt", &ep_a.id().to_string()));

        // C syncs with both A and B: C receives public.txt, never Csere - B.
        run_outgoing_session(&ep_c, ep_a.addr(), ep_a.id(), &ctx_c, &st_tx)
            .await
            .unwrap();
        run_outgoing_session(&ep_c, ep_b.addr(), ep_b.id(), &ctx_c, &st_tx)
            .await
            .unwrap();

        assert_eq!(std::fs::read(ctx_c.cfg.sync_dir.join("public.txt")).unwrap(), b"for-all");
        assert!(!ctx_c.cfg.sync_dir.join("Csere - B").exists());

        server_a.abort();
        server_b.abort();
        ep_a.close().await;
        ep_b.close().await;
        ep_c.close().await;
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn e2e_folder_rename_and_move_survive_clock_skew() {
        let base = std::env::temp_dir().join(format!("filepass_skew_{}", now_unix_ms()));
        let dir_a = base.join("node_a");
        let dir_b = base.join("node_b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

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

        let ctx_a = test_ctx(dir_a, &key, Role::Host, ep_a.id().to_string());
        let ctx_b = test_ctx(dir_b, &key, Role::Peer, ep_b.id().to_string());

        std::fs::create_dir_all(ctx_a.cfg.sync_dir.join("istvan")).unwrap();
        std::fs::write(ctx_a.cfg.sync_dir.join("istvan/big.bin"), b"clock-skew-payload").unwrap();

        // Seed A's state with timestamps 5 minutes in the future to simulate clock skew.
        let mut st_a = SyncState::default();
        reconcile_local_dir(&ctx_a.cfg.sync_dir, &mut st_a).unwrap();
        let future_ts = now_unix_ms() + 300_000;
        st_a.observe_timestamp(future_ts);
        st_a.dirs.insert(
            "istvan".into(),
            DirState::Present {
                updated_at_ms: future_ts,
            },
        );
        if let Some(EntryState::Present { updated_at_ms, .. }) = st_a.entries.get_mut("istvan/big.bin") {
            *updated_at_ms = future_ts;
        }
        st_a.save(&ctx_a.state_path).unwrap();

        let st_tx = dummy_status_tx();
        let accept_a = ep_a.clone();
        let accept_ctx = Arc::clone(&ctx_a);
        let accept_st = st_tx.clone();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                if let Some(incoming) = accept_a.accept().await {
                    let c = Arc::clone(&accept_ctx);
                    let st = accept_st.clone();
                    tokio::spawn(async move {
                        let _ = handle_incoming_connection(incoming, &c, &st).await;
                    });
                }
            }
        });

        // B pulls istvan/big.bin from A and observes A's future HLC timestamp.
        run_outgoing_session(&ep_b, ep_a.addr(), ep_a.id(), &ctx_b, &st_tx)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(ctx_b.cfg.sync_dir.join("istvan/big.bin")).unwrap(),
            b"clock-skew-payload"
        );

        // Now B renames istvan -> public even though B's wall clock is 5 minutes behind A's timestamp.
        std::fs::rename(
            ctx_b.cfg.sync_dir.join("istvan"),
            ctx_b.cfg.sync_dir.join("public"),
        )
        .unwrap();

        run_outgoing_session(&ep_b, ep_a.addr(), ep_a.id(), &ctx_b, &st_tx)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(ctx_a.cfg.sync_dir.join("public/big.bin")).unwrap(),
            b"clock-skew-payload"
        );
        assert!(!ctx_a.cfg.sync_dir.join("istvan").exists());
        assert!(ctx_b.cfg.sync_dir.join("public/big.bin").exists());
        assert!(!ctx_b.cfg.sync_dir.join("istvan").exists());

        server.abort();
        ep_a.close().await;
        ep_b.close().await;
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn e2e_permission_edit_propagates_to_peers() {
        let base = std::env::temp_dir().join(format!("filepass_permedit_{}", now_unix_ms()));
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
        let ctx_c = test_ctx(dir_c, &key, Role::Peer, ep_c.id().to_string());

        let mut perms_a = FolderPermissions::default();
        perms_a.set_rule(
            "istvan",
            FolderVisibility::SelectedPeers {
                allowed_peers: vec![ep_b.id().to_string()],
                read_only_peers: vec![],
            },
        );
        perms_a.save(&ctx_a.permissions_path).unwrap();

        std::fs::create_dir_all(ctx_a.cfg.sync_dir.join("istvan")).unwrap();
        std::fs::write(ctx_a.cfg.sync_dir.join("istvan/doc.txt"), b"shared-later").unwrap();

        let st_tx = dummy_status_tx();
        let accept_a = ep_a.clone();
        let accept_ctx_a = Arc::clone(&ctx_a);
        let accept_st_a = st_tx.clone();
        let server_a = tokio::spawn(async move {
            for _ in 0..3 {
                if let Some(incoming) = accept_a.accept().await {
                    let c = Arc::clone(&accept_ctx_a);
                    let st = accept_st_a.clone();
                    tokio::spawn(async move {
                        let _ = handle_incoming_connection(incoming, &c, &st).await;
                    });
                }
            }
        });

        let accept_b = ep_b.clone();
        let accept_ctx_b = Arc::clone(&ctx_b);
        let accept_st_b = st_tx.clone();
        let server_b = tokio::spawn(async move {
            for _ in 0..2 {
                if let Some(incoming) = accept_b.accept().await {
                    let c = Arc::clone(&accept_ctx_b);
                    let st = accept_st_b.clone();
                    tokio::spawn(async move {
                        let _ = handle_incoming_connection(incoming, &c, &st).await;
                    });
                }
            }
        });

        // 1. A <-> B: B gets istvan/doc.txt and adopts SelectedPeers; C cannot pull it from B.
        run_outgoing_session(&ep_b, ep_a.addr(), ep_a.id(), &ctx_b, &st_tx)
            .await
            .unwrap();
        assert!(ctx_b.cfg.sync_dir.join("istvan/doc.txt").exists());

        run_outgoing_session(&ep_c, ep_b.addr(), ep_b.id(), &ctx_c, &st_tx)
            .await
            .unwrap();
        assert!(!ctx_c.cfg.sync_dir.join("istvan/doc.txt").exists());

        // 2. A widens `istvan` to SharedAll. B receives update and propagates to C.
        tokio::time::sleep(Duration::from_millis(20)).await;
        perms_a.set_rule("istvan", FolderVisibility::SharedAll);
        perms_a.save(&ctx_a.permissions_path).unwrap();

        run_outgoing_session(&ep_b, ep_a.addr(), ep_a.id(), &ctx_b, &st_tx)
            .await
            .unwrap();
        let perms_b = FolderPermissions::load(&ctx_b.permissions_path).unwrap();
        assert!(perms_b.can_peer_read("istvan/doc.txt", &ep_c.id().to_string()));

        run_outgoing_session(&ep_c, ep_b.addr(), ep_b.id(), &ctx_c, &st_tx)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(ctx_c.cfg.sync_dir.join("istvan/doc.txt")).unwrap(),
            b"shared-later"
        );

        server_a.abort();
        server_b.abort();
        ep_a.close().await;
        ep_b.close().await;
        ep_c.close().await;
        let _ = std::fs::remove_dir_all(&base);
    }
}

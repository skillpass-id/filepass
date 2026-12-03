use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use walkdir::WalkDir;

use crate::config::{
    apply_new_sync_key, dashboard_url_file_path, env_file_path, log_file_path,
    permissions_file_path, state_file_path, ui_token_file_path,
};
use crate::engine::{DashboardHandle, EngineCommand, EngineStatus};
use crate::permissions::{FolderPermissions, FolderVisibility, normalize_folder_key};
use crate::places::{open_in_file_manager, reveal_in_file_manager};
use crate::protocol::TransferProgress;
use crate::state::{
    EntryState, PARTIAL_DIR_NAME, SyncState, TRASH_DIR_NAME, TrashItem, list_trash_items,
    restore_from_trash, safe_join,
};
use crate::updater::{
    CURRENT_VERSION, InstallOutcome, UpdateStatus, check_updates_status, current_target_triple,
    install_release_tag_with_progress,
};

const DASHBOARD_HTML: &str = include_str!("dashboard.html");
const FAVICON_SVG: &str = include_str!("../assets/favicon.svg");
const FAVICON_ICO: &[u8] = include_bytes!("../assets/filepass.ico");
const PREFERRED_UI_PORT: u16 = 47831;

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct UiServerInfo {
    pub url: String,
    pub port: u16,
    pub token: String,
}

#[derive(Serialize)]
struct PeerDto {
    endpoint_id: String,
    short_id: String,
    device_name: String,
    online: bool,
    connection_kind: String,
    last_seen_ms: u64,
    file_count: usize,
}

#[derive(Serialize)]
struct FileDto {
    path: String,
    size: u64,
    updated_at_ms: u64,
    local_only: bool,
    synced_peers: usize,
    total_peers: usize,
    missing_peers: Vec<String>,
}

#[derive(Serialize)]
struct FolderDto {
    name: String,
    file_count: usize,
    total_bytes: u64,
    visibility: FolderVisibility,
    visible_on_peers: Vec<String>,
    only_local: bool,
}

#[derive(Serialize)]
struct AppMetaDto {
    version: String,
    target: String,
    developer: String,
    website: String,
    exe_path: String,
    config_path: String,
}

#[derive(Serialize)]
struct DashboardDto {
    status: EngineStatus,
    key: String,
    device_name: String,
    sync_dir: String,
    app_meta: AppMetaDto,
    active_transfer: Option<TransferProgress>,
    update: UpdateStatus,
    peers: Vec<PeerDto>,
    folders: Vec<FolderDto>,
    files: Vec<FileDto>,
    trash: Vec<TrashItem>,
}

#[derive(Deserialize)]
struct RestoreReq {
    stamp: String,
    rel_path: String,
}

#[derive(Deserialize)]
struct InstallUpdateReq {
    tag: String,
}

#[derive(Deserialize)]
struct SetPermissionReq {
    folder: String,
    mode: String,
    #[serde(default)]
    allowed_peers: Vec<String>,
    #[serde(default)]
    read_only_peers: Vec<String>,
}

#[derive(Deserialize)]
struct CreateFolderReq {
    name: String,
    mode: String,
    #[serde(default)]
    allowed_peers: Vec<String>,
}

#[derive(Deserialize)]
struct RenameFolderReq {
    old_name: String,
    new_name: String,
}

#[derive(Deserialize)]
struct SetKeyReq {
    #[serde(default)]
    key: String,
    #[serde(default)]
    generate: bool,
}

fn rename_folder_sync(
    sync_dir: &Path,
    perms: &mut FolderPermissions,
    old_name: &str,
    new_name: &str,
) -> Result<()> {
    let old_key = normalize_folder_key(old_name);
    let new_key = normalize_folder_key(new_name);
    if old_key.is_empty() || new_key.is_empty() {
        bail!("Érvénytelen mappanév");
    }
    if old_key == new_key {
        return Ok(());
    }
    let old_disk = safe_join(sync_dir, &old_key)?;
    let new_disk = safe_join(sync_dir, &new_key)?;
    if !old_disk.is_dir() {
        bail!("A forrásmappa nem található: {old_key}");
    }
    if new_disk.exists() {
        bail!("Már létezik ilyen nevű mappa vagy fájl: {new_key}");
    }
    if let Some(parent) = new_disk.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(&old_disk, &new_disk)
        .with_context(|| format!("Nem sikerült átnevezni: {old_key} -> {new_key}"))?;
    perms.rename_folder_rule(&old_key, &new_key);
    Ok(())
}

fn load_or_create_ui_token() -> String {
    if let Ok(path) = ui_token_file_path() {
        if let Ok(existing) = std::fs::read_to_string(&path) {
            let trimmed = existing.trim().to_string();
            if trimmed.len() >= 16 {
                return trimmed;
            }
        }
        let mut tok_bytes = [0u8; 16];
        rand::rng().fill_bytes(&mut tok_bytes);
        let token = hex::encode(tok_bytes);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&path, &token);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        return token;
    }
    let mut tok_bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut tok_bytes);
    hex::encode(tok_bytes)
}

pub async fn start_ui_server(dashboard: Arc<DashboardHandle>) -> Result<UiServerInfo> {
    let listener = match TcpListener::bind(("127.0.0.1", PREFERRED_UI_PORT)).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind("127.0.0.1:0").await?,
    };
    let token = load_or_create_ui_token();
    start_ui_server_with_listener(dashboard, listener, token, true).await
}

async fn start_ui_server_with_listener(
    dashboard: Arc<DashboardHandle>,
    listener: TcpListener,
    token: String,
    write_url_file: bool,
) -> Result<UiServerInfo> {
    let port = listener.local_addr()?.port();
    let url = format!("http://127.0.0.1:{port}/?token={token}");

    if write_url_file && let Ok(path) = dashboard_url_file_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&path, &url);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
    }

    let expected_token = token.clone();
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let dash = Arc::clone(&dashboard);
                    let tok = expected_token.clone();
                    tokio::spawn(async move {
                        let _ = handle_http(stream, dash, &tok).await;
                    });
                }
                Err(e) => {
                    crate::config::append_log_line(&format!("[ui] accept error (retrying): {e}"));
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    });

    Ok(UiServerInfo { url, port, token })
}

async fn handle_http(
    mut stream: TcpStream,
    dash: Arc<DashboardHandle>,
    expected_token: &str,
) -> Result<()> {
    let mut buf = vec![0u8; 16 * 1024];
    let mut total = 0usize;
    let header_end;
    loop {
        let n = match tokio::time::timeout(Duration::from_secs(10), stream.read(&mut buf[total..])).await {
            Ok(res) => res?,
            Err(_) => return Ok(()),
        };
        if n == 0 {
            return Ok(());
        }
        total += n;
        if let Some(pos) = buf[..total].windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if total >= buf.len() {
            write_resp(&mut stream, "400 Bad Request", "text/plain", b"Header too large").await?;
            return Ok(());
        }
    }

    let head = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head.lines();
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let full_target = parts.next().unwrap_or("/");

    let (path, query) = full_target.split_once('?').unwrap_or((full_target, ""));

    // Serve favicons (GET and HEAD) without requiring the auth token so browsers never log 401.
    if (method == "GET" || method == "HEAD") && path == "/favicon.ico" {
        let body = if method == "HEAD" { &[][..] } else { FAVICON_ICO };
        write_resp(&mut stream, "200 OK", "image/x-icon", body).await?;
        return Ok(());
    }
    if (method == "GET" || method == "HEAD") && path == "/favicon.svg" {
        let body = if method == "HEAD" {
            &[][..]
        } else {
            FAVICON_SVG.as_bytes()
        };
        write_resp(&mut stream, "200 OK", "image/svg+xml; charset=utf-8", body).await?;
        return Ok(());
    }

    let mut header_token: Option<&str> = None;
    let mut content_length: usize = 0;

    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("x-filepass-token") {
                header_token = Some(v.trim());
            } else if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0).min(64 * 1024);
            }
        }
    }

    let query_token = query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == "token")
        .map(|(_, v)| v);

    let provided_token = header_token.or(query_token).unwrap_or("");
    if provided_token != expected_token {
        write_resp(&mut stream, "401 Unauthorized", "text/plain; charset=utf-8", b"Unauthorized").await?;
        return Ok(());
    }

    let mut body = buf[header_end..total].to_vec();
    while body.len() < content_length {
        let mut extra = vec![0u8; content_length - body.len()];
        let n = match tokio::time::timeout(Duration::from_secs(10), stream.read(&mut extra)).await {
            Ok(res) => res?,
            Err(_) => return Ok(()),
        };
        if n == 0 {
            break;
        }
        body.extend_from_slice(&extra[..n]);
    }

    match (method, path) {
        ("GET", "/") => {
            let html = DASHBOARD_HTML.replace("{{FAVICON_SVG}}", FAVICON_SVG);
            write_resp(&mut stream, "200 OK", "text/html; charset=utf-8", html.as_bytes()).await?;
        }
        ("GET", "/api/dashboard") => {
            let dto = build_dashboard_dto(&dash).await;
            let json = serde_json::to_vec(&dto)?;
            write_resp(&mut stream, "200 OK", "application/json; charset=utf-8", &json).await?;
        }
        ("GET", "/api/diagnostics") => {
            let diag = build_diagnostics_dto(&dash).await;
            let json = serde_json::to_vec(&diag)?;
            write_resp(&mut stream, "200 OK", "application/json; charset=utf-8", &json).await?;
        }
        ("POST", "/api/sync-now") => {
            let _ = dash.cmd_tx.try_send(EngineCommand::SyncNow);
            write_resp(&mut stream, "200 OK", "application/json", b"{\"ok\":true}").await?;
        }
        ("POST", "/api/toggle-pause") => {
            let _ = dash.cmd_tx.try_send(EngineCommand::TogglePause);
            write_resp(&mut stream, "200 OK", "application/json", b"{\"ok\":true}").await?;
        }
        ("POST", "/api/open-folder") => {
            open_in_file_manager(&dash.cfg.sync_dir);
            write_resp(&mut stream, "200 OK", "application/json", b"{\"ok\":true}").await?;
        }
        ("POST", "/api/reveal-folder") => {
            reveal_in_file_manager(&dash.cfg.sync_dir);
            write_resp(&mut stream, "200 OK", "application/json", b"{\"ok\":true}").await?;
        }
        ("POST", "/api/key/set") => {
            let req: SetKeyReq = serde_json::from_slice(&body)?;
            let raw_key = if req.generate || req.key.trim().is_empty() {
                None
            } else {
                Some(req.key.as_str())
            };
            match apply_new_sync_key(&dash.cfg, raw_key) {
                Ok((next_cfg, changed)) => {
                    let payload = serde_json::to_vec(&serde_json::json!({
                        "ok": true,
                        "key": next_cfg.key,
                        "restarting": changed
                    }))?;
                    write_resp(&mut stream, "200 OK", "application/json; charset=utf-8", &payload).await?;

                    if changed {
                        let flag = Arc::clone(&dash.restart_flag);
                        let tx = dash.cmd_tx.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(350)).await;
                            flag.store(true, Ordering::SeqCst);
                            let _ = tx.send(EngineCommand::Shutdown).await;
                        });
                    }
                }
                Err(e) => {
                    let payload = serde_json::to_vec(&serde_json::json!({
                        "ok": false,
                        "error": format!("{e:#}")
                    }))?;
                    write_resp(&mut stream, "400 Bad Request", "application/json; charset=utf-8", &payload).await?;
                }
            }
        }
        ("POST", "/api/permissions/set") => {
            let req: SetPermissionReq = serde_json::from_slice(&body)?;
            let key = normalize_folder_key(&req.folder);
            let vis = build_visibility(&req.mode, req.allowed_peers, req.read_only_peers);
            let widened = !matches!(vis, FolderVisibility::LocalOnly);
            {
                let mut perms = dash.permissions.write().await;
                perms.set_rule(&key, vis);
                if let Ok(path) = permissions_file_path() {
                    perms.save(&path)?;
                }
            }
            if widened {
                let mut st = state_file_path()
                    .ok()
                    .and_then(|p| SyncState::load(&p).ok())
                    .unwrap_or_else(|| dash.local_state.try_read().map(|g| g.clone()).unwrap_or_default());
                if st.bump_folder_timestamps(&key) {
                    if let Ok(path) = state_file_path() {
                        let _ = st.save(&path);
                    }
                    *dash.local_state.write().await = st;
                }
            }
            let _ = dash.cmd_tx.try_send(EngineCommand::SyncNow);
            write_resp(&mut stream, "200 OK", "application/json", b"{\"ok\":true}").await?;
        }
        ("POST", "/api/folders/create") => {
            let req: CreateFolderReq = serde_json::from_slice(&body)?;
            let key = normalize_folder_key(&req.name);
            let target = safe_join(&dash.cfg.sync_dir, &key)?;
            std::fs::create_dir_all(&target)?;
            let vis = build_visibility(&req.mode, req.allowed_peers, Vec::new());
            {
                let mut perms = dash.permissions.write().await;
                perms.set_rule(&key, vis);
                if let Ok(path) = permissions_file_path() {
                    perms.save(&path)?;
                }
            }
            let _ = dash.cmd_tx.try_send(EngineCommand::SyncNow);
            write_resp(&mut stream, "200 OK", "application/json", b"{\"ok\":true}").await?;
        }
        ("POST", "/api/folders/rename") => {
            let req: RenameFolderReq = serde_json::from_slice(&body)?;
            let res = {
                let mut perms = dash.permissions.write().await;
                let r = rename_folder_sync(&dash.cfg.sync_dir, &mut perms, &req.old_name, &req.new_name);
                if r.is_ok()
                    && let Ok(path) = permissions_file_path()
                {
                    let _ = perms.save(&path);
                }
                r
            };
            match res {
                Ok(()) => {
                    let _ = dash.cmd_tx.try_send(EngineCommand::SyncNow);
                    write_resp(&mut stream, "200 OK", "application/json", b"{\"ok\":true}").await?;
                }
                Err(e) => {
                    let payload = serde_json::to_vec(&serde_json::json!({
                        "ok": false,
                        "error": format!("{e:#}")
                    }))?;
                    write_resp(&mut stream, "400 Bad Request", "application/json; charset=utf-8", &payload).await?;
                }
            }
        }
        ("POST", "/api/trash/restore") => {
            let req: RestoreReq = serde_json::from_slice(&body)?;
            restore_from_trash(&dash.cfg.sync_dir, &req.stamp, &req.rel_path)?;
            let _ = dash.cmd_tx.try_send(EngineCommand::SyncNow);
            write_resp(&mut stream, "200 OK", "application/json", b"{\"ok\":true}").await?;
        }
        ("POST", "/api/updates/check") => {
            let upd = check_updates_status(&dash.cfg.update_repo).await;
            *dash.updater.write().await = upd.clone();
            let _ = dash.cmd_tx.try_send(EngineCommand::CheckUpdates);
            let json = serde_json::to_vec(&upd)?;
            write_resp(&mut stream, "200 OK", "application/json; charset=utf-8", &json).await?;
        }
        ("POST", "/api/updates/install") => {
            let req: InstallUpdateReq = serde_json::from_slice(&body)?;
            {
                let mut upd = dash.updater.write().await;
                if upd.installing {
                    let payload = serde_json::to_vec(&serde_json::json!({
                        "ok": false,
                        "error": "A frissítés már folyamatban van."
                    }))?;
                    write_resp(&mut stream, "409 Conflict", "application/json; charset=utf-8", &payload).await?;
                    return Ok(());
                }
                upd.installing = true;
                upd.last_error = None;
                upd.install_stage = Some(format!("Frissítés előkészítése ({})…", req.tag));
                upd.install_progress_pct = Some(2);
            }

            let dash_upd = Arc::clone(&dash);
            let repo = dash.cfg.update_repo.clone();
            let tag = req.tag.clone();

            tokio::spawn(async move {
                let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel::<(String, Option<u8>)>();
                let dash_progress = Arc::clone(&dash_upd);
                let progress_task = tokio::spawn(async move {
                    while let Some((stage, pct)) = prx.recv().await {
                        let mut upd = dash_progress.updater.write().await;
                        upd.install_stage = Some(stage);
                        upd.install_progress_pct = pct;
                    }
                });

                let res = install_release_tag_with_progress(&repo, &tag, Some(ptx)).await;
                let _ = progress_task.await;

                match res {
                    Ok(InstallOutcome::Installed(installed_tag)) => {
                        {
                            let mut upd = dash_upd.updater.write().await;
                            upd.install_stage = Some(format!(
                                "Sikeres telepítés ({installed_tag})! A FilePass most újraindul…"
                            ));
                            upd.install_progress_pct = Some(100);
                        }
                        tokio::time::sleep(Duration::from_millis(650)).await;
                        dash_upd.restart_flag.store(true, Ordering::SeqCst);
                        let _ = dash_upd.cmd_tx.send(EngineCommand::Shutdown).await;
                    }
                    Ok(InstallOutcome::AlreadyUpToDate(cur)) => {
                        let mut upd = dash_upd.updater.write().await;
                        upd.installing = false;
                        upd.install_stage = Some(format!("Már a legújabb verzió fut ({cur})."));
                        upd.install_progress_pct = Some(100);
                    }
                    Err(e) => {
                        let mut upd = dash_upd.updater.write().await;
                        upd.installing = false;
                        upd.install_stage = None;
                        upd.install_progress_pct = None;
                        upd.last_error = Some(format!("{e:#}"));
                    }
                }
            });

            let payload = serde_json::to_vec(&serde_json::json!({
                "ok": true,
                "started": true,
                "tag": req.tag
            }))?;
            write_resp(&mut stream, "202 Accepted", "application/json; charset=utf-8", &payload).await?;
        }
        _ => {
            write_resp(&mut stream, "404 Not Found", "text/plain", b"Not Found").await?;
        }
    }

    Ok(())
}

fn build_visibility(
    mode: &str,
    allowed_peers: Vec<String>,
    read_only_peers: Vec<String>,
) -> FolderVisibility {
    match mode {
        "local_only" => FolderVisibility::LocalOnly,
        "selected_peers" => FolderVisibility::SelectedPeers {
            allowed_peers,
            read_only_peers,
        },
        _ => FolderVisibility::SharedAll,
    }
}

async fn build_dashboard_dto(dash: &DashboardHandle) -> DashboardDto {
    let status = dash.status.borrow().clone();
    let local = dash.local_state.read().await.clone();
    let snaps = dash.peer_snapshots.read().await.clone();
    let perms = dash.permissions.read().await.clone();
    let active_transfer = dash.active_transfer.read().await.clone();
    let update = dash.updater.read().await.clone();

    let peers: Vec<PeerDto> = snaps
        .values()
        .map(|s| {
            let file_count = s
                .manifest
                .values()
                .filter(|e| matches!(e, EntryState::Present { .. }))
                .count();
            let short = &s.endpoint_id[..8.min(s.endpoint_id.len())];
            PeerDto {
                endpoint_id: s.endpoint_id.clone(),
                short_id: format!("{short}…"),
                device_name: s.device_name.clone(),
                online: s.online,
                connection_kind: s.connection_kind.clone(),
                last_seen_ms: s.last_seen_ms,
                file_count,
            }
        })
        .collect();

    // Discover folders on disk + rules off the Tokio worker threads.
    let mut folder_names: BTreeSet<String> = perms.rules.keys().cloned().collect();
    let sync_root = dash.cfg.sync_dir.clone();
    if let Ok(Ok(scanned)) = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<String>> {
        let mut found = Vec::new();
        if sync_root.exists() {
            for entry in WalkDir::new(&sync_root)
                .max_depth(3)
                .into_iter()
                .filter_entry(|e| {
                    let name = e.file_name().to_string_lossy();
                    name != TRASH_DIR_NAME && name != PARTIAL_DIR_NAME && name != ".git"
                })
                .filter_map(Result::ok)
            {
                if entry.file_type().is_dir()
                    && let Ok(rel) = entry.path().strip_prefix(&sync_root)
                {
                    let norm = normalize_folder_key(&rel.to_string_lossy());
                    if !norm.is_empty() {
                        found.push(norm);
                    }
                }
            }
        }
        Ok(found)
    })
    .await
    {
        for norm in scanned {
            folder_names.insert(norm);
        }
    }

    let mut folder_stats: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    let mut files = Vec::new();
    for (path, entry) in &local.entries {
        if let EntryState::Present {
            size,
            updated_at_ms,
            sha256,
            ..
        } = entry
        {
            if let Some((top, _)) = path.split_once('/') {
                folder_names.insert(top.to_string());
                let st = folder_stats.entry(top.to_string()).or_insert((0, 0));
                st.0 += 1;
                st.1 += *size;
            }
            // Also count nested folder rules accurately
            for fname in &folder_names {
                if fname.contains('/') && path.starts_with(&format!("{fname}/")) {
                    let st = folder_stats.entry(fname.clone()).or_insert((0, 0));
                    st.0 += 1;
                    st.1 += *size;
                }
            }

            let local_only = perms.is_local_only(path);
            let mut synced_peers = 0usize;
            let mut total_peers = 0usize;
            let mut missing_peers = Vec::new();

            if !local_only {
                for peer in snaps.values() {
                    if !perms.can_peer_read(path, &peer.endpoint_id) {
                        continue;
                    }
                    total_peers += 1;
                    let has_match = matches!(
                        peer.manifest.get(path),
                        Some(EntryState::Present { sha256: p_hash, .. }) if p_hash == sha256
                    );
                    if has_match {
                        synced_peers += 1;
                    } else {
                        missing_peers.push(peer.device_name.clone());
                    }
                }
            }

            files.push(FileDto {
                path: path.clone(),
                size: *size,
                updated_at_ms: *updated_at_ms,
                local_only,
                synced_peers,
                total_peers,
                missing_peers,
            });
        }
    }

    let folders: Vec<FolderDto> = folder_names
        .into_iter()
        .map(|name| {
            let (file_count, total_bytes) = folder_stats.get(&name).copied().unwrap_or((0, 0));
            let visibility = perms.rule_for_path(&name);
            let only_local = matches!(visibility, FolderVisibility::LocalOnly);
            let sample_path = format!("{name}/_");
            let visible_on_peers = snaps
                .values()
                .filter(|p| perms.can_peer_read(&sample_path, &p.endpoint_id))
                .map(|p| p.device_name.clone())
                .collect();
            FolderDto {
                name,
                file_count,
                total_bytes,
                visibility,
                visible_on_peers,
                only_local,
            }
        })
        .collect();

    let trash = list_trash_items(&dash.cfg.sync_dir).unwrap_or_default();
    let exe_path = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let config_path = env_file_path()
        .map(|p| p.display().to_string())
        .unwrap_or_default();

    DashboardDto {
        status,
        key: dash.cfg.key.clone(),
        device_name: dash.cfg.device_name.clone(),
        sync_dir: dash.cfg.sync_dir.display().to_string(),
        app_meta: AppMetaDto {
            version: format!("v{CURRENT_VERSION}"),
            target: current_target_triple().to_string(),
            developer: "SuperSkiller.com ZRt. · Kerek István".to_string(),
            website: "https://skillpass.id".to_string(),
            exe_path,
            config_path,
        },
        active_transfer,
        update,
        peers,
        folders,
        files,
        trash,
    }
}

pub fn redact_sensitive_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if raw[i..].starts_with("FP-") {
            let rest = &raw[i + 3..];
            let len = rest
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
                .count();
            if len >= 8 {
                out.push_str("FP-****");
                i += 3 + len;
                continue;
            }
        }
        if raw[i..].starts_with("token=") {
            out.push_str("token=****");
            i += 6;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            continue;
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

async fn build_diagnostics_dto(dash: &DashboardHandle) -> serde_json::Value {
    let status = dash.status.borrow().clone();
    let upd = dash.updater.read().await.clone();
    let recent_logs = log_file_path()
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|txt| {
            let lines: Vec<&str> = txt.lines().collect();
            let start = lines.len().saturating_sub(60);
            redact_sensitive_text(&lines[start..].join("\n"))
        })
        .unwrap_or_else(|| "Nincs naplófájl.".to_string());

    serde_json::json!({
        "version": format!("v{CURRENT_VERSION}"),
        "target": current_target_triple(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "device_name": dash.cfg.device_name,
        "sync_dir": dash.cfg.sync_dir.display().to_string(),
        "config_path": env_file_path().map(|p| p.display().to_string()).unwrap_or_default(),
        "log_path": log_file_path().map(|p| p.display().to_string()).unwrap_or_default(),
        "state_label": status.state_label,
        "connected_peers": status.connected_peers,
        "known_peers": status.known_peers,
        "last_update_error": upd.last_error,
        "recent_logs": recent_logs,
    })
}

async fn write_resp(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthMode, generate_sync_key, normalize_key};
    use crate::config::{Config, Role};
    use tokio::sync::{mpsc, watch};

    #[tokio::test]
    async fn ui_server_requires_token_and_serves_dashboard() {
        let dir = std::env::temp_dir().join(format!("filepass_ui_{}", crate::state::now_unix_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = generate_sync_key();
        let norm = normalize_key(&key).unwrap();
        let cfg = Config {
            key: key.clone(),
            normalized_key: norm,
            role: Role::Host,
            sync_dir: dir.clone(),
            device_name: "ui-test".into(),
            sync_interval_secs: 15,
            auth_mode: AuthMode::PreSharedKey { key },
            update_repo: "skillpass-id/filepass".into(),
        };
        let (cmd_tx, _cmd_rx) = mpsc::channel(4);
        let (_st_tx, st_rx) = watch::channel(EngineStatus {
            endpoint_id: "abc".into(),
            connected_peers: 0,
            known_peers: 0,
            last_sync: None,
            paused: false,
            state_label: "Online".into(),
            available_update: None,
        });
        let dash = Arc::new(DashboardHandle::new(cfg, st_rx, cmd_tx));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let info = start_ui_server_with_listener(dash, listener, "testtoken12345678".into(), false)
            .await
            .unwrap();

        let mut s_fav = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        s_fav
            .write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut out_fav = Vec::new();
        s_fav.read_to_end(&mut out_fav).await.unwrap();
        assert!(String::from_utf8_lossy(&out_fav).starts_with("HTTP/1.1 200"));

        let mut s_head = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        s_head
            .write_all(b"HEAD /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut out_head = Vec::new();
        s_head.read_to_end(&mut out_head).await.unwrap();
        assert!(String::from_utf8_lossy(&out_head).starts_with("HTTP/1.1 200"));

        let mut s1 = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        s1.write_all(b"GET /api/dashboard HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut out1 = Vec::new();
        s1.read_to_end(&mut out1).await.unwrap();
        assert!(String::from_utf8_lossy(&out1).starts_with("HTTP/1.1 401"));

        let mut s2 = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        let req = format!(
            "GET /api/dashboard?token={} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            info.token
        );
        s2.write_all(req.as_bytes()).await.unwrap();
        let mut out2 = Vec::new();
        s2.read_to_end(&mut out2).await.unwrap();
        let resp2 = String::from_utf8_lossy(&out2);
        assert!(resp2.starts_with("HTTP/1.1 200"));
        assert!(resp2.contains("ui-test"));
        assert!(resp2.contains("SuperSkiller.com ZRt."));

        let mut s_html = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        let req_html = format!("GET /?token={} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n", info.token);
        s_html.write_all(req_html.as_bytes()).await.unwrap();
        let mut out_html = Vec::new();
        s_html.read_to_end(&mut out_html).await.unwrap();
        let resp_html = String::from_utf8_lossy(&out_html);
        assert!(resp_html.starts_with("HTTP/1.1 200"));
        assert!(resp_html.contains("SkillPass.ID"));
        assert!(resp_html.contains("FilePass"));

        // Invalid key returns 400 JSON without mutating configuration
        let bad_body = br#"{"key":"BAD"}"#;
        let mut s_bad_key = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        let req_bad_key = format!(
            "POST /api/key/set?token={} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            info.token,
            bad_body.len(),
            std::str::from_utf8(bad_body).unwrap()
        );
        s_bad_key.write_all(req_bad_key.as_bytes()).await.unwrap();
        let mut out_bad_key = Vec::new();
        s_bad_key.read_to_end(&mut out_bad_key).await.unwrap();
        let resp_bad_key = String::from_utf8_lossy(&out_bad_key);
        assert!(resp_bad_key.starts_with("HTTP/1.1 400"));
        assert!(resp_bad_key.contains("\"ok\":false"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_folder_sync_moves_dir_and_permission_rule() {
        let dir = std::env::temp_dir().join(format!("filepass_rename_ui_{}", crate::state::now_unix_ms()));
        std::fs::create_dir_all(dir.join("old_box")).unwrap();
        std::fs::write(dir.join("old_box/file.txt"), b"ok").unwrap();

        let mut perms = FolderPermissions::default();
        perms.set_rule(
            "old_box",
            FolderVisibility::SelectedPeers {
                allowed_peers: vec!["peer1".into()],
                read_only_peers: vec![],
            },
        );

        rename_folder_sync(&dir, &mut perms, "old_box", "new_box").unwrap();
        assert!(!dir.join("old_box").exists());
        assert_eq!(std::fs::read(dir.join("new_box/file.txt")).unwrap(), b"ok");
        assert!(perms.can_peer_read("new_box/file.txt", "peer1"));
        assert!(perms.can_peer_read("old_box/file.txt", "peer1") == false || !perms.rules.contains_key("old_box"));

        // Renaming onto existing folder returns clear error.
        std::fs::create_dir_all(dir.join("existing")).unwrap();
        assert!(rename_folder_sync(&dir, &mut perms, "new_box", "existing").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn diagnostics_redacts_sync_keys_and_ui_tokens() {
        let raw = "Key=FP-ABCD-EFGH-JKLM-NPQR-2345 url=http://127.0.0.1:47831/?token=0123456789abcdef0123456789abcdef ok";
        let clean = redact_sensitive_text(raw);
        assert!(!clean.contains("ABCD"));
        assert!(!clean.contains("0123456789abcdef"));
        assert!(clean.contains("FP-****"));
        assert!(clean.contains("token=****"));
    }
}

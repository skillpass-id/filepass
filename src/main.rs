mod auth;
mod autostart;
mod config;
mod engine;
mod permissions;
mod places;
mod protocol;
mod state;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod tray;
mod ui;
mod updater;

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::Result;
use clap::{Parser, Subcommand};
use tokio::sync::{mpsc, watch};

use crate::auth::{derive_host_endpoint_id, format_key, generate_sync_key, normalize_key};
use crate::config::{
    Config, DEFAULT_UPDATE_REPO, PeerStore, Role, dashboard_url_file_path, default_device_name,
    default_sync_dir, env_file_path,
};
use crate::engine::{DashboardHandle, EngineCommand, EngineStatus, run_engine};
use crate::places::{open_url, pin_sync_folder};

#[derive(Parser)]
#[command(
    name = "filepass",
    version,
    about = "Titkosított peer-to-peer fájlszinkronizáló LAN-on és interneten keresztül (.env kulccsal)"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Első indítási varázsló: kulcs generálása vagy meglévő megadása, .env mentése
    Init {
        /// Meglévő szinkronizációs kulcs megadása interaktív kérdés nélkül
        #[arg(long)]
        key: Option<String>,
        /// Szinkronizált mappa útvonala (alapértelmezett: ~/FilePass)
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Automatikus új kulcs generálása kérdés nélkül
        #[arg(long)]
        auto: bool,
    },
    /// Háttérben futó headless szinkronizáló indítása (ikon nélkül)
    Daemon,
    /// Az aktuális szinkronizációs kulcs kiírása
    Key,
    /// Állapot, végpont-azonosító és ismert gépek listázása
    Status,
    /// A szinkronizált mappa kitűzése a Finder / Intéző / Fájlkezelő kedvencei közé
    PinFolder,
    /// A futó FilePass helyi webes állapotfelületének megnyitása
    Ui,
    /// Frissítés a legújabb vagy egy megadott GitHub verzióra (visszaállás is)
    Update {
        /// Cél verzió tag (pl. v0.2.0), alapértelmezett: latest
        #[arg(long)]
        version: Option<String>,
    },
    /// Elérhető GitHub kiadások és változásnapló listázása
    Versions,
    /// Automatikus indulás telepítése bejelentkezéskor
    InstallAutostart,
    /// Automatikus indulás eltávolítása
    UninstallAutostart,
    /// A FilePass program teljes eltávolítása (a szinkron mappát megtartja)
    Uninstall {
        /// A konfigurációs fájlokat (.env, kulcs) is törli a ~/.config/filepass mappából
        #[arg(long)]
        purge: bool,
    },
}

fn ensure_or_auto_init() -> Result<(Config, bool)> {
    let env_path = env_file_path()?;
    if env_path.exists() || std::env::var("FILEPASS_KEY").is_ok() {
        return Ok((Config::load()?, false));
    }

    let key = generate_sync_key();
    let normalized_key = normalize_key(&key)?;
    let cfg = Config {
        key,
        normalized_key,
        role: Role::Host,
        sync_dir: default_sync_dir()?,
        device_name: default_device_name(),
        sync_interval_secs: 15,
        auth_mode: auth::AuthMode::PreSharedKey {
            key: String::new(),
        },
        update_repo: DEFAULT_UPDATE_REPO.to_string(),
    };
    let saved = cfg.save_env()?;
    std::fs::create_dir_all(&cfg.sync_dir)?;
    let loaded = Config::load()?;
    println!(
        "Új FilePass kulcs generálva és mentve ({}): {}",
        saved.display(),
        loaded.key
    );

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        tray::copy_to_clipboard(&loaded.key);
        tray::notify_os(
            "FilePass elindult",
            &format!("Új kulcs generálva (vágólapra másolva): {}", loaded.key),
        );
    }

    Ok((loaded, true))
}

fn run_init(key_arg: Option<String>, dir_arg: Option<PathBuf>, auto: bool) -> Result<()> {
    let sync_dir = dir_arg.unwrap_or(default_sync_dir()?);

    let (key, role) = if let Some(raw) = key_arg {
        let norm = normalize_key(&raw)?;
        (format_key(&norm), Role::Peer)
    } else if auto {
        (generate_sync_key(), Role::Host)
    } else {
        println!();
        println!("=== FilePass beállítás ===");
        println!("1) Új kulcs generálása (első gép)");
        println!("2) Meglévő kulcs megadása (további gép csatlakoztatása)");
        print!("Válassz [1/2] (Enter = 1): ");
        io::stdout().flush()?;

        let mut choice = String::new();
        io::stdin().lock().read_line(&mut choice)?;
        if choice.trim() == "2" {
            print!("Add meg a másik gép FilePass kulcsát: ");
            io::stdout().flush()?;
            let mut input_key = String::new();
            io::stdin().lock().read_line(&mut input_key)?;
            let norm = normalize_key(&input_key)?;
            (format_key(&norm), Role::Peer)
        } else {
            (generate_sync_key(), Role::Host)
        }
    };

    let normalized_key = normalize_key(&key)?;
    let cfg = Config {
        key: format_key(&normalized_key),
        normalized_key: normalized_key.clone(),
        role,
        sync_dir,
        device_name: default_device_name(),
        sync_interval_secs: 15,
        auth_mode: auth::AuthMode::PreSharedKey {
            key: format_key(&normalized_key),
        },
        update_repo: DEFAULT_UPDATE_REPO.to_string(),
    };
    let saved_path = cfg.save_env()?;
    std::fs::create_dir_all(&cfg.sync_dir)?;

    println!();
    println!("+--------------------------------------------------+");
    println!("| FilePass kulcs: {:<32} |", cfg.key);
    println!("+--------------------------------------------------+");
    println!("Szinkron mappa : {}", cfg.sync_dir.display());
    println!("Konfiguráció   : {}", saved_path.display());
    println!("Szerepkör      : {}", cfg.role.as_str());
    println!();
    println!("Másold ezt a kulcsot a többi gépre is a csatlakozáshoz!");
    Ok(())
}

fn print_status() -> Result<()> {
    let cfg = Config::load()?;
    let secret = cfg.load_or_create_device_secret()?;
    let self_id = secret.public().to_string();
    let host_id = derive_host_endpoint_id(&cfg.normalized_key).to_string();
    let peers = PeerStore::load_for_config(&cfg, &self_id)?;

    println!("FilePass v{} állapot", updater::CURRENT_VERSION);
    println!("  Konfiguráció   : {}", env_file_path()?.display());
    println!("  Kulcs          : {}", cfg.key);
    println!("  Hitelesítés    : {:?}", cfg.auth_mode);
    println!("  Szerepkör      : {}", cfg.role.as_str());
    println!("  Eszköz neve    : {}", cfg.device_name);
    println!("  Szinkron mappa : {}", cfg.sync_dir.display());
    println!("  Frissítő repó  : {}", cfg.update_repo);
    println!("  Endpoint ID    : {self_id}");
    println!("  Host ID        : {host_id}");
    println!("  Ismert társak  : {}", peers.peers.len());
    for p in peers.peers {
        println!("    - {p}");
    }
    if let Ok(url_file) = dashboard_url_file_path()
        && let Ok(url) = std::fs::read_to_string(url_file)
    {
        println!("  Helyi UI       : {}", url.trim());
    }
    Ok(())
}

fn open_running_ui() -> Result<()> {
    let url_file = dashboard_url_file_path()?;
    if let Ok(url) = std::fs::read_to_string(&url_file) {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            println!("Felület megnyitása: {trimmed}");
            open_url(trimmed);
            return Ok(());
        }
    }
    anyhow::bail!("A FilePass háttérfolyamat jelenleg nem fut. Indítsd el a `filepass` paranccsal!");
}

fn configured_update_repo() -> String {
    Config::load()
        .map(|c| c.update_repo)
        .unwrap_or_else(|_| DEFAULT_UPDATE_REPO.to_string())
}

fn run_versions_cli() -> Result<()> {
    let repo = configured_update_repo();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let status = rt.block_on(updater::check_updates_status(&repo));

    println!("FilePass jelenlegi verzió: v{} ({})", status.current_version, status.target);
    println!("GitHub repó: {}", status.repo);
    if let Some(err) = status.last_error {
        anyhow::bail!("Nem sikerült lekérni a kiadásokat: {err}");
    }
    for r in status.releases {
        let mark = if r.is_current {
            " [TELEPÍTETT]"
        } else if r.is_newer {
            " [ÚJABB]"
        } else {
            ""
        };
        println!("\n* {} ({}){}", r.tag, r.published_at, mark);
        if !r.body.trim().is_empty() {
            for line in r.body.lines() {
                println!("  {line}");
            }
        }
    }
    Ok(())
}

fn run_update_cli(version: Option<String>) -> Result<()> {
    let repo = configured_update_repo();
    let target = version.unwrap_or_else(|| "latest".to_string());
    println!("FilePass frissítés ellenőrzése ({repo} -> {target})...");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    match rt.block_on(updater::install_release_tag(&repo, &target))? {
        updater::InstallOutcome::AlreadyUpToDate(cur) => {
            println!("A FilePass már naprakész ({cur}), nincs szükség letöltésre.");
        }
        updater::InstallOutcome::Installed(installed) => {
            println!("Sikeresen telepítve: {installed}!");
            if autostart::restart_if_installed().unwrap_or(false) {
                println!("A háttérben futó FilePass szolgáltatás újraindult az új verzióval.");
            } else {
                println!("Indítsd újra a `filepass` alkalmazást az új verzió aktiválásához.");
            }
        }
    }
    Ok(())
}

fn run_uninstall_cli(purge: bool) -> Result<()> {
    let _ = autostart::uninstall_autostart();

    if purge
        && let Ok(cfg_dir) = config::config_dir()
        && cfg_dir.exists()
    {
        std::fs::remove_dir_all(&cfg_dir)?;
        println!("Konfiguráció törölve: {}", cfg_dir.display());
    }

    if let Ok(exe) = std::env::current_exe() {
        #[cfg(not(target_os = "windows"))]
        {
            let _ = std::fs::remove_file(&exe);
            println!("Bináris eltávolítva: {}", exe.display());
        }
        #[cfg(target_os = "windows")]
        {
            let cmd_str = format!(
                "ping 127.0.0.1 -n 3 > nul & del /F /Q \"{}\"",
                exe.display()
            );
            let _ = std::process::Command::new("cmd")
                .args(["/C", &cmd_str])
                .spawn();
            println!("A filepass.exe eltávolítása ütemezve: {}", exe.display());
        }
    }

    println!("A FilePass eltávolítva. A szinkronizált fájljaid (~/FilePass) sértetlenül megmaradtak.");
    Ok(())
}

fn restart_into_current_exe() -> Result<()> {
    let exe = std::env::current_exe()?;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(exe).args(&args).exec();
        Err(err.into())
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new(exe)
            .args(&args)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        Ok(())
    }
}

fn run_headless(cfg: Config) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let should_restart = rt.block_on(async move {
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (status_tx, status_rx) = watch::channel(EngineStatus {
            endpoint_id: String::new(),
            connected_peers: 0,
            known_peers: 0,
            last_sync: None,
            paused: false,
            state_label: "Indítás…".to_string(),
            available_update: None,
        });

        let dashboard = Arc::new(DashboardHandle::new(cfg.clone(), status_rx, cmd_tx.clone()));
        if let Ok(ui_info) = ui::start_ui_server(Arc::clone(&dashboard)).await {
            println!("FilePass webes felület: {}", ui_info.url);
        }

        let ctrl_c_tx = cmd_tx.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = ctrl_c_tx.send(EngineCommand::Shutdown).await;
        });

        println!(
            "FilePass v{} háttér-szinkron elindult ({}, mappa: {})",
            updater::CURRENT_VERSION,
            cfg.key,
            cfg.sync_dir.display()
        );
        let res = run_engine(cfg, cmd_rx, status_tx, Some(Arc::clone(&dashboard))).await;
        if let Ok(p) = dashboard_url_file_path() {
            let _ = std::fs::remove_file(p);
        }
        res.map(|_| dashboard.restart_flag.load(Ordering::SeqCst))
    })?;

    if should_restart {
        restart_into_current_exe()?;
    }
    Ok(())
}

fn run_default_mode(cfg: Config) -> Result<()> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (status_tx, status_rx) = watch::channel(EngineStatus {
            endpoint_id: String::new(),
            connected_peers: 0,
            known_peers: 0,
            last_sync: None,
            paused: false,
            state_label: "Indítás…".to_string(),
            available_update: None,
        });

        let dashboard = Arc::new(DashboardHandle::new(
            cfg.clone(),
            status_rx.clone(),
            cmd_tx.clone(),
        ));
        let engine_cfg = cfg.clone();
        let engine_dash = Arc::clone(&dashboard);
        let (ui_url_tx, ui_url_rx) = std::sync::mpsc::channel();

        let engine_handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(async move {
                let ui_url = match ui::start_ui_server(Arc::clone(&engine_dash)).await {
                    Ok(info) => info.url,
                    Err(_) => String::new(),
                };
                let _ = ui_url_tx.send(ui_url);
                config::append_log_line(&format!(
                    "FilePass v{} elindult (eszköz: {})",
                    updater::CURRENT_VERSION,
                    engine_cfg.device_name
                ));
                if let Err(e) = run_engine(engine_cfg, cmd_rx, status_tx, Some(engine_dash)).await {
                    config::append_log_line(&format!("[engine] Stopped with error: {e:#}"));
                    eprintln!("[engine] Stopped with error: {e:#}");
                }
                if let Ok(p) = dashboard_url_file_path() {
                    let _ = std::fs::remove_file(p);
                }
            });
        });

        let ui_url = ui_url_rx.recv().unwrap_or_default();
        let tray_restart = tray::run_tray_loop(cfg, ui_url, cmd_tx, status_rx)?;
        let _ = engine_handle.join();

        if tray_restart || dashboard.restart_flag.load(Ordering::SeqCst) {
            restart_into_current_exe()?;
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        run_headless(cfg)
    }
}

fn main() -> Result<()> {
    updater::cleanup_old_binary();
    let cli = Cli::parse();

    match cli.command {
        None => {
            let (cfg, _) = ensure_or_auto_init()?;
            run_default_mode(cfg)
        }
        Some(Commands::Daemon) => {
            let (cfg, _) = ensure_or_auto_init()?;
            run_headless(cfg)
        }
        Some(Commands::Init { key, dir, auto }) => run_init(key, dir, auto),
        Some(Commands::Key) => {
            let cfg = Config::load()?;
            println!("{}", cfg.key);
            Ok(())
        }
        Some(Commands::Status) => print_status(),
        Some(Commands::PinFolder) => {
            let cfg = Config::load()?;
            pin_sync_folder(&cfg.sync_dir)
        }
        Some(Commands::Ui) => open_running_ui(),
        Some(Commands::Update { version }) => run_update_cli(version),
        Some(Commands::Versions) => run_versions_cli(),
        Some(Commands::InstallAutostart) => autostart::install_autostart(),
        Some(Commands::UninstallAutostart) => autostart::uninstall_autostart(),
        Some(Commands::Uninstall { purge }) => run_uninstall_cli(purge),
    }
}

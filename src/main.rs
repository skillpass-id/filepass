mod auth;
mod autostart;
mod config;
mod engine;
mod protocol;
mod state;
#[cfg(target_os = "macos")]
mod tray;

use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use tokio::sync::{mpsc, watch};

use crate::auth::{derive_host_endpoint_id, format_key, generate_sync_key, normalize_key};
use crate::config::{
    Config, PeerStore, Role, default_device_name, default_sync_dir, env_file_path,
};
use crate::engine::{EngineCommand, EngineStatus, run_engine};

#[derive(Parser)]
#[command(
    name = "filepass",
    version,
    about = "Titkosított peer-to-peer fájlszinkronizáló interneten keresztül (.env kulccsal)"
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
    /// Automatikus indulás telepítése bejelentkezéskor (macOS LaunchAgent / Linux systemd)
    InstallAutostart,
    /// Automatikus indulás eltávolítása
    UninstallAutostart,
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
    };
    let saved = cfg.save_env()?;
    std::fs::create_dir_all(&cfg.sync_dir)?;
    let loaded = Config::load()?;
    println!("Új FilePass kulcs generálva és mentve ({}): {}", saved.display(), loaded.key);

    #[cfg(target_os = "macos")]
    {
        tray::copy_to_clipboard(&loaded.key);
        tray::notify_macos(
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
        normalized_key,
        role,
        sync_dir,
        device_name: default_device_name(),
        sync_interval_secs: 15,
        auth_mode: auth::AuthMode::PreSharedKey {
            key: format_key(&normalize_key(&key)?),
        },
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

    println!("FilePass állapot");
    println!("  Konfiguráció   : {}", env_file_path()?.display());
    println!("  Kulcs          : {}", cfg.key);
    println!("  Hitelesítés    : {:?}", cfg.auth_mode);
    println!("  Szerepkör      : {}", cfg.role.as_str());
    println!("  Eszköz neve    : {}", cfg.device_name);
    println!("  Szinkron mappa : {}", cfg.sync_dir.display());
    println!("  Endpoint ID    : {self_id}");
    println!("  Host ID        : {host_id}");
    println!("  Ismert társak  : {}", peers.peers.len());
    for p in peers.peers {
        println!("    - {p}");
    }
    Ok(())
}

fn run_headless(cfg: Config) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (status_tx, _status_rx) = watch::channel(EngineStatus {
            endpoint_id: String::new(),
            connected_peers: 0,
            known_peers: 0,
            last_sync: None,
            paused: false,
            state_label: "Indítás…".to_string(),
        });

        let ctrl_c_tx = cmd_tx.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = ctrl_c_tx.send(EngineCommand::Shutdown).await;
        });

        println!(
            "FilePass háttér-szinkron elindult ({}, mappa: {})",
            cfg.key,
            cfg.sync_dir.display()
        );
        run_engine(cfg, cmd_rx, status_tx).await
    })
}

fn run_default_mode(cfg: Config) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (status_tx, status_rx) = watch::channel(EngineStatus {
            endpoint_id: String::new(),
            connected_peers: 0,
            known_peers: 0,
            last_sync: None,
            paused: false,
            state_label: "Indítás…".to_string(),
        });

        let engine_cfg = cfg.clone();
        let engine_handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            if let Err(e) = rt.block_on(run_engine(engine_cfg, cmd_rx, status_tx)) {
                eprintln!("[engine] Stopped with error: {e:#}");
            }
        });

        let restart = tray::run_tray_loop(cfg, cmd_tx, status_rx)?;
        let _ = engine_handle.join();

        if restart {
            use std::os::unix::process::CommandExt;
            let exe = std::env::current_exe()?;
            let err = std::process::Command::new(exe).exec();
            return Err(err.into());
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    {
        run_headless(cfg)
    }
}

fn main() -> Result<()> {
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
        Some(Commands::InstallAutostart) => autostart::install_autostart(),
        Some(Commands::UninstallAutostart) => autostart::uninstall_autostart(),
    }
}

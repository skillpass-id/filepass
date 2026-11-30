use std::fs;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result};

const MACOS_LABEL: &str = "id.skillpass.filepass";

fn current_binary_path() -> Result<PathBuf> {
    std::env::current_exe().context("Could not resolve current executable path")
}

#[cfg(target_os = "macos")]
fn plist_path() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("Missing HOME")?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{MACOS_LABEL}.plist")))
}

#[cfg(target_os = "macos")]
fn macos_uid() -> String {
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "501".to_string())
}

pub fn install_autostart() -> Result<()> {
    let exe = current_binary_path()?;

    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").context("Missing HOME")?;
        let log_dir = PathBuf::from(&home).join("Library").join("Logs");
        fs::create_dir_all(&log_dir)?;
        let log_file = log_dir.join("filepass.log");

        let plist = plist_path()?;
        if let Some(parent) = plist.parent() {
            fs::create_dir_all(parent)?;
        }

        let content = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{MACOS_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>{}</string>
    <key>StandardErrorPath</key>
    <string>{}</string>
</dict>
</plist>
"#,
            exe.display(),
            log_file.display(),
            log_file.display()
        );

        fs::write(&plist, content)?;
        let domain = format!("gui/{}", macos_uid());
        let plist_str = plist.to_string_lossy().to_string();

        let _ = Command::new("launchctl")
            .args(["bootout", &domain, &plist_str])
            .output();

        let status = Command::new("launchctl")
            .args(["bootstrap", &domain, &plist_str])
            .status()
            .context("Failed to run launchctl bootstrap")?;

        if !status.success() {
            let legacy = Command::new("launchctl")
                .args(["load", "-w", &plist_str])
                .status();
            if legacy.is_err() || !legacy.unwrap().success() {
                eprintln!(
                    "Figyelem: a LaunchAgent fájl létrejött ({}), de a launchctl betöltése figyelmeztetést adott.",
                    plist.display()
                );
            }
        }
        println!("macOS automatikus indítás beállítva: {}", plist.display());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        let home = std::env::var("HOME").context("Missing HOME")?;
        let unit_dir = PathBuf::from(home)
            .join(".config")
            .join("systemd")
            .join("user");
        fs::create_dir_all(&unit_dir)?;
        let unit_path = unit_dir.join("filepass.service");

        let unit = format!(
            "[Unit]\n\
             Description=FilePass encrypted P2P file sync\n\
             After=network-online.target\n\
             \n\
             [Service]\n\
             ExecStart={} daemon\n\
             Restart=on-failure\n\
             RestartSec=5\n\
             \n\
             [Install]\n\
             WantedBy=default.target\n",
            exe.display()
        );
        fs::write(&unit_path, unit)?;

        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .status();
        let _ = Command::new("systemctl")
            .args(["--user", "enable", "--now", "filepass.service"])
            .status();

        println!("Linux systemd user service beállítva: {}", unit_path.display());
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = exe;
        anyhow::bail!("Autostart is only implemented on macOS and Linux");
    }
}

pub fn uninstall_autostart() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let plist = plist_path()?;
        let domain = format!("gui/{}", macos_uid());
        let plist_str = plist.to_string_lossy().to_string();
        let _ = Command::new("launchctl")
            .args(["bootout", &domain, &plist_str])
            .output();
        if plist.exists() {
            fs::remove_file(&plist)?;
        }
        println!("macOS automatikus indítás eltávolítva.");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        let home = std::env::var("HOME").context("Missing HOME")?;
        let unit_path = PathBuf::from(home)
            .join(".config")
            .join("systemd")
            .join("user")
            .join("filepass.service");
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", "filepass.service"])
            .status();
        if unit_path.exists() {
            fs::remove_file(&unit_path)?;
        }
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .status();
        println!("Linux systemd user service eltávolítva.");
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Ok(())
    }
}

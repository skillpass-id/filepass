use std::fs;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result};

#[cfg(target_os = "macos")]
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

#[cfg(target_os = "windows")]
fn windows_vbs_path() -> Result<PathBuf> {
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("USERPROFILE"))
        .context("Missing LOCALAPPDATA / USERPROFILE")?;
    Ok(PathBuf::from(base)
        .join("FilePass")
        .join("launch-filepass.vbs"))
}

#[cfg(target_os = "windows")]
pub fn stop_other_filepass_processes() {
    let pid_filter = format!("PID ne {}", std::process::id());
    let _ = Command::new("taskkill")
        .args(["/F", "/FI", "IMAGENAME eq filepass.exe", "/FI", &pid_filter])
        .output();
    std::thread::sleep(std::time::Duration::from_millis(450));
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

    #[cfg(target_os = "windows")]
    {
        let vbs_path = windows_vbs_path()?;
        if let Some(parent) = vbs_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let exe_str = exe.display().to_string().replace('"', "\"\"");
        let vbs_content = format!(
            "CreateObject(\"Wscript.Shell\").Run \"\"\"{exe_str}\"\"\", 0, False\r\n"
        );
        fs::write(&vbs_path, vbs_content)?;

        let reg_val = format!("wscript.exe \"{}\"", vbs_path.display());
        let status = Command::new("reg")
            .args([
                "add",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "FilePass",
                "/t",
                "REG_SZ",
                "/d",
                &reg_val,
                "/f",
            ])
            .status()
            .context("Failed to write Windows Startup registry entry")?;

        if !status.success() {
            anyhow::bail!("reg add failed for FilePass autostart");
        }

        stop_other_filepass_processes();
        let _ = Command::new("wscript.exe").arg(&vbs_path).spawn();
        println!("Windows automatikus indítás beállítva és elindítva: {}", vbs_path.display());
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

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = exe;
        anyhow::bail!("Autostart is only implemented on macOS, Windows, and Linux");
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

    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("reg")
            .args([
                "delete",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "FilePass",
                "/f",
            ])
            .output();
        if let Ok(vbs) = windows_vbs_path()
            && vbs.exists()
        {
            let _ = fs::remove_file(vbs);
        }
        stop_other_filepass_processes();
        println!("Windows automatikus indítás eltávolítva.");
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

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Ok(())
    }
}

pub fn restart_if_installed() -> Result<bool> {
    #[cfg(target_os = "macos")]
    {
        let plist = plist_path()?;
        if !plist.exists() {
            return Ok(false);
        }
        let target = format!("gui/{}/{}", macos_uid(), MACOS_LABEL);
        let status = Command::new("launchctl")
            .args(["kickstart", "-k", &target])
            .status();
        if status.is_ok_and(|s| s.success()) {
            return Ok(true);
        }
        install_autostart()?;
        Ok(true)
    }

    #[cfg(target_os = "linux")]
    {
        let home = std::env::var("HOME").context("Missing HOME")?;
        let unit_path = PathBuf::from(home)
            .join(".config")
            .join("systemd")
            .join("user")
            .join("filepass.service");
        if !unit_path.exists() {
            return Ok(false);
        }
        let _ = Command::new("systemctl")
            .args(["--user", "restart", "filepass.service"])
            .status();
        Ok(true)
    }

    #[cfg(target_os = "windows")]
    {
        let vbs = windows_vbs_path()?;
        if !vbs.exists() {
            return Ok(false);
        }
        stop_other_filepass_processes();
        let _ = Command::new("wscript.exe").arg(&vbs).spawn();
        Ok(true)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Ok(false)
    }
}

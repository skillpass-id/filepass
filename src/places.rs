use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::Result;

#[cfg(target_os = "macos")]
const FOLDER_ICON_PNG: &[u8] = include_bytes!("../assets/icon-512.png");

#[cfg(target_os = "windows")]
const FOLDER_ICON_ICO: &[u8] = include_bytes!("../assets/filepass.ico");

pub fn open_in_file_manager(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(path).spawn();

    #[cfg(target_os = "windows")]
    let _ = Command::new("explorer").arg(path).spawn();

    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open").arg(path).spawn();
}

pub fn reveal_in_file_manager(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").args(["-R"]).arg(path).spawn();

    #[cfg(target_os = "windows")]
    let _ = Command::new("explorer")
        .arg(format!("/select,{}", path.display()))
        .spawn();

    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open")
        .arg(path.parent().unwrap_or(path))
        .spawn();
}

pub fn open_url(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(url).spawn();

    #[cfg(target_os = "windows")]
    let _ = Command::new("cmd").args(["/C", "start", "", url]).spawn();

    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open").arg(url).spawn();
}

/// Applies the SkillPass.ID folder icon and pins the sync folder into OS Favorites / Quick Access.
pub fn pin_sync_folder(sync_dir: &Path) -> Result<()> {
    fs::create_dir_all(sync_dir)?;

    #[cfg(target_os = "macos")]
    {
        let cfg_dir = crate::config::config_dir()?;
        fs::create_dir_all(&cfg_dir)?;
        let icon_path = cfg_dir.join("icon-512.png");
        fs::write(&icon_path, FOLDER_ICON_PNG)?;

        let jxa = format!(
            "ObjC.import('AppKit');\n\
             var ws = $.NSWorkspace.sharedWorkspace;\n\
             var img = $.NSImage.alloc.initWithContentsOfFile('{}');\n\
             if (img) {{ ws.setIconForFileOptions(img, '{}', 0); }}",
            icon_path.display().to_string().replace('\'', "\\'"),
            sync_dir.display().to_string().replace('\'', "\\'")
        );
        let _ = Command::new("osascript")
            .args(["-l", "JavaScript", "-e", &jxa])
            .output();

        // Try adding to Finder Sidebar Favorites via Ctrl+Cmd+T (best-effort; requires Accessibility permission).
        let sidebar_script = format!(
            "tell application \"Finder\"\n\
                set targetAlias to POSIX file \"{}\" as alias\n\
                reveal targetAlias\n\
                activate\n\
            end tell\n\
            delay 0.3\n\
            tell application \"System Events\"\n\
                tell process \"Finder\"\n\
                    keystroke \"t\" using {{command down, control down}}\n\
                end tell\n\
            end tell",
            sync_dir.display().to_string().replace('"', "\\\"")
        );
        match Command::new("osascript").args(["-e", &sidebar_script]).output() {
            Ok(out) if out.status.success() => {
                println!("Finder Kedvencekhez adva és mappa-ikon beállítva: {}", sync_dir.display());
            }
            _ => {
                println!("Mappa-ikon beállítva: {}", sync_dir.display());
                println!("Tipp: ha nem jelent meg automatikusan a Finder Kedvencek között, nyomd meg a mappán a Ctrl+Cmd+T billentyűt vagy húzd az oldalsávba.");
            }
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        let cfg_dir = crate::config::config_dir()?;
        fs::create_dir_all(&cfg_dir)?;
        let ico_path = cfg_dir.join("filepass.ico");
        fs::write(&ico_path, FOLDER_ICON_ICO)?;

        let desktop_ini = sync_dir.join("desktop.ini");
        let ini_content = format!(
            "[.ShellClassInfo]\r\nIconResource={},0\r\n",
            ico_path.display()
        );
        let _ = Command::new("attrib")
            .args(["-s", "-h", &desktop_ini.to_string_lossy()])
            .output();
        fs::write(&desktop_ini, ini_content)?;
        let _ = Command::new("attrib")
            .args(["+s", "+h", &desktop_ini.to_string_lossy()])
            .output();
        let _ = Command::new("attrib")
            .args(["+r", &sync_dir.to_string_lossy()])
            .output();

        let ps_cmd = format!(
            "$s = New-Object -ComObject Shell.Application; \
             $ns = $s.Namespace('{}'); \
             if ($ns) {{ $ns.Self.InvokeVerb('pintohome') }}",
            sync_dir.display().to_string().replace('\'', "''")
        );
        let _ = Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps_cmd])
            .output();
        println!("Windows Gyors eléréshez (Quick Access) kitűzve: {}", sync_dir.display());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        let home = std::env::var("HOME").unwrap_or_default();
        if !home.is_empty() {
            let gtk_dir = Path::new(&home).join(".config").join("gtk-3.0");
            fs::create_dir_all(&gtk_dir)?;
            let bookmarks_path = gtk_dir.join("bookmarks");
            let entry = format!("file://{} FilePass", sync_dir.display());
            let existing = fs::read_to_string(&bookmarks_path).unwrap_or_default();
            if !existing.lines().any(|l| l.starts_with(&format!("file://{}", sync_dir.display()))) {
                let mut updated = existing;
                if !updated.is_empty() && !updated.ends_with('\n') {
                    updated.push('\n');
                }
                updated.push_str(&entry);
                updated.push('\n');
                fs::write(&bookmarks_path, updated)?;
            }
            println!("Linux fájlkezelő könyvjelzőkhöz adva: {}", sync_dir.display());
        }
        Ok(())
    }
}

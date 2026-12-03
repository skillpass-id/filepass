use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::config_dir;
use crate::state::now_unix_ms;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag: String,
    pub name: String,
    pub published_at: String,
    pub body: String,
    pub has_asset: bool,
    pub asset_url: Option<String>,
    pub checksums_url: Option<String>,
    pub is_current: bool,
    pub is_newer: bool,
    pub is_older: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub current_version: String,
    pub target: String,
    pub repo: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub last_checked_ms: u64,
    pub installing: bool,
    pub install_stage: Option<String>,
    pub install_progress_pct: Option<u8>,
    pub last_error: Option<String>,
    pub releases: Vec<ReleaseInfo>,
}

impl UpdateStatus {
    pub fn initial(repo: &str) -> Self {
        Self {
            current_version: CURRENT_VERSION.to_string(),
            target: current_target_triple().to_string(),
            repo: repo.to_string(),
            latest_version: None,
            update_available: false,
            last_checked_ms: 0,
            installing: false,
            install_stage: None,
            install_progress_pct: None,
            last_error: None,
            releases: Vec::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    name: Option<String>,
    published_at: Option<String>,
    body: Option<String>,
    draft: bool,
    prerelease: bool,
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

pub fn current_target_triple() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "x86_64-pc-windows-msvc"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    {
        "unknown"
    }
}

pub fn target_archive_name() -> String {
    let target = current_target_triple();
    #[cfg(target_os = "windows")]
    {
        format!("filepass-{target}.zip")
    }
    #[cfg(not(target_os = "windows"))]
    {
        format!("filepass-{target}.tar.gz")
    }
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    match (parse_semver(a), parse_semver(b)) {
        (Some(va), Some(vb)) => va.cmp(&vb),
        _ => a.cmp(b),
    }
}

fn http_client() -> Result<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .user_agent(format!("FilePass/{CURRENT_VERSION}"))
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .context("Failed to create HTTP client")
}

fn http_api_client() -> Result<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .user_agent(format!("FilePass/{CURRENT_VERSION}"))
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .context("Failed to create GitHub API HTTP client")
}

pub async fn fetch_releases(repo: &str) -> Result<Vec<ReleaseInfo>> {
    let client = http_api_client()?;
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page=15");
    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .with_context(|| format!("GitHub API request failed: {url}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        bail!("GitHub API error ({status}): {text}");
    }

    let bytes = resp.bytes().await?;
    let gh_releases: Vec<GhRelease> = serde_json::from_slice(&bytes)?;
    let expected_archive = target_archive_name();
    let mut out = Vec::new();

    for r in gh_releases {
        if r.draft || r.prerelease {
            continue;
        }
        let asset_url = r
            .assets
            .iter()
            .find(|a| a.name == expected_archive)
            .map(|a| a.browser_download_url.clone());
        let checksums_url = r
            .assets
            .iter()
            .find(|a| a.name == "checksums.txt")
            .map(|a| a.browser_download_url.clone());

        let cmp = compare_versions(&r.tag_name, CURRENT_VERSION);
        let published = r
            .published_at
            .unwrap_or_default()
            .split('T')
            .next()
            .unwrap_or("")
            .to_string();

        out.push(ReleaseInfo {
            tag: r.tag_name.clone(),
            name: r.name.unwrap_or_else(|| r.tag_name.clone()),
            published_at: published,
            body: r.body.unwrap_or_default(),
            has_asset: asset_url.is_some(),
            asset_url,
            checksums_url,
            is_current: cmp == Ordering::Equal,
            is_newer: cmp == Ordering::Greater,
            is_older: cmp == Ordering::Less,
        });
    }

    Ok(out)
}

pub async fn check_updates_status(repo: &str) -> UpdateStatus {
    let mut status = UpdateStatus::initial(repo);
    status.last_checked_ms = now_unix_ms();

    match fetch_releases(repo).await {
        Ok(releases) => {
            if let Some(newest) = releases.iter().find(|r| r.has_asset && r.is_newer) {
                status.latest_version = Some(newest.tag.clone());
                status.update_available = true;
            } else if let Some(first) = releases.first() {
                status.latest_version = Some(first.tag.clone());
            }
            status.releases = releases;
        }
        Err(e) => {
            status.last_error = Some(format!("{e:#}"));
        }
    }

    status
}

pub fn verify_checksum(archive_bytes: &[u8], archive_name: &str, checksums_text: &str) -> Result<()> {
    let actual = hex::encode(Sha256::digest(archive_bytes));
    let expected = checksums_text
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let hash = parts.next()?;
            let name = parts.next()?.trim_start_matches("./");
            Some((hash.to_ascii_lowercase(), name))
        })
        .find(|(_, name)| *name == archive_name)
        .map(|(hash, _)| hash);

    match expected {
        Some(exp) if exp == actual => Ok(()),
        Some(exp) => bail!("SHA-256 checksum mismatch for {archive_name}: expected {exp}, got {actual}"),
        None => bail!("Archive {archive_name} not listed in checksums.txt"),
    }
}

pub fn cleanup_old_binary() {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && let Ok(entries) = fs::read_dir(dir)
    {
        let prefix = exe
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| format!("{n}.old"))
            .unwrap_or_else(|| "filepass.old".to_string());
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(&prefix) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn backup_current_binary(current_exe: &Path) {
    if let Ok(cfg_dir) = config_dir() {
        let versions_dir = cfg_dir.join("versions");
        if fs::create_dir_all(&versions_dir).is_ok() {
            #[cfg(target_os = "windows")]
            let name = format!("filepass-v{CURRENT_VERSION}.exe");
            #[cfg(not(target_os = "windows"))]
            let name = format!("filepass-v{CURRENT_VERSION}");
            let _ = fs::copy(current_exe, versions_dir.join(name));
        }
    }
}

pub enum InstallOutcome {
    Installed(String),
    AlreadyUpToDate(String),
}

pub fn should_skip_latest_install(latest_tag: &str, current_version: &str) -> bool {
    compare_versions(latest_tag, current_version) != Ordering::Greater
}

fn emit_install_progress(
    tx: Option<&tokio::sync::mpsc::UnboundedSender<(String, Option<u8>)>>,
    stage: &str,
    pct: Option<u8>,
) {
    if let Some(tx) = tx {
        let _ = tx.send((stage.to_string(), pct));
    }
}

/// Downloads, SHA-256 verifies, and installs the given release tag (or `"latest"`),
/// streaming live download/verification/installation progress into `progress_tx` when supplied.
pub async fn install_release_tag_with_progress(
    repo: &str,
    requested_tag: &str,
    progress_tx: Option<tokio::sync::mpsc::UnboundedSender<(String, Option<u8>)>>,
) -> Result<InstallOutcome> {
    emit_install_progress(
        progress_tx.as_ref(),
        &format!("Kiadás adatainak lekérése ({requested_tag})…"),
        Some(5),
    );

    let releases = fetch_releases(repo).await?;
    let is_latest = requested_tag.eq_ignore_ascii_case("latest");
    let target_release = if is_latest {
        releases
            .iter()
            .find(|r| r.has_asset)
            .context("No release with a matching binary for this platform was found")?
    } else {
        releases
            .iter()
            .find(|r| {
                r.tag == requested_tag
                    || r.tag.trim_start_matches('v') == requested_tag.trim_start_matches('v')
            })
            .with_context(|| format!("Release '{requested_tag}' not found on GitHub"))?
    };

    if is_latest && should_skip_latest_install(&target_release.tag, CURRENT_VERSION) {
        return Ok(InstallOutcome::AlreadyUpToDate(format!("v{CURRENT_VERSION}")));
    }

    let asset_url = target_release
        .asset_url
        .as_deref()
        .with_context(|| format!("Release {} has no binary for {}", target_release.tag, current_target_triple()))?;

    let client = http_client()?;
    let archive_name = target_archive_name();
    emit_install_progress(
        progress_tx.as_ref(),
        &format!("Csomag letöltése ({})…", target_release.tag),
        Some(10),
    );

    let mut resp = client
        .get(asset_url)
        .send()
        .await?
        .error_for_status()?;
    let total_len = resp.content_length();
    let mut archive_bytes = total_len.map(|n| Vec::with_capacity(n as usize)).unwrap_or_default();
    let mut last_reported_pct: u8 = 10;
    let mut last_report_at = std::time::Instant::now();

    while let Some(chunk) = resp.chunk().await? {
        archive_bytes.extend_from_slice(&chunk);
        if let Some(tx) = progress_tx.as_ref() {
            let pct = match total_len {
                Some(total) if total > 0 => {
                    let ratio = (archive_bytes.len() as f64) / (total as f64);
                    (10.0 + ratio * 65.0).clamp(10.0, 75.0) as u8
                }
                _ => 40,
            };
            if pct >= last_reported_pct.saturating_add(2)
                || last_report_at.elapsed() >= std::time::Duration::from_millis(200)
            {
                last_reported_pct = pct;
                last_report_at = std::time::Instant::now();
                let mb_done = archive_bytes.len() as f64 / (1024.0 * 1024.0);
                let label = match total_len {
                    Some(total) if total > 0 => {
                        let mb_total = total as f64 / (1024.0 * 1024.0);
                        format!("Letöltés ({}): {:.1} / {:.1} MB…", target_release.tag, mb_done, mb_total)
                    }
                    _ => format!("Letöltés ({}): {:.1} MB…", target_release.tag, mb_done),
                };
                emit_install_progress(Some(tx), &label, Some(pct));
            }
        }
    }

    if let Some(cs_url) = &target_release.checksums_url {
        emit_install_progress(
            progress_tx.as_ref(),
            "SHA-256 aláírás ellenőrzése…",
            Some(82),
        );
        let cs_text = client
            .get(cs_url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        verify_checksum(&archive_bytes, &archive_name, &cs_text)?;
    }

    emit_install_progress(
        progress_tx.as_ref(),
        "Kicsomagolás és bináris cseréje…",
        Some(92),
    );

    let tmp_dir = std::env::temp_dir().join(format!("filepass_update_{}", now_unix_ms()));
    fs::create_dir_all(&tmp_dir)?;
    let archive_path = tmp_dir.join(&archive_name);
    fs::write(&archive_path, &archive_bytes)?;

    let extracted_bin = extract_binary(&archive_path, &tmp_dir)?;
    let current_exe = std::env::current_exe().context("Cannot determine current executable path")?;
    backup_current_binary(&current_exe);
    replace_executable(&extracted_bin, &current_exe)?;

    let _ = fs::remove_dir_all(&tmp_dir);
    emit_install_progress(
        progress_tx.as_ref(),
        &format!("Telepítés kész ({})! Újraindítás folyamatban…", target_release.tag),
        Some(100),
    );
    Ok(InstallOutcome::Installed(target_release.tag.clone()))
}

/// Downloads, SHA-256 verifies, and installs the given release tag (or `"latest"`).
pub async fn install_release_tag(repo: &str, requested_tag: &str) -> Result<InstallOutcome> {
    install_release_tag_with_progress(repo, requested_tag, None).await
}

fn extract_binary(archive_path: &Path, tmp_dir: &Path) -> Result<PathBuf> {
    #[cfg(not(target_os = "windows"))]
    {
        let status = Command::new("tar")
            .args([
                "-xzf",
                &archive_path.to_string_lossy(),
                "-C",
                &tmp_dir.to_string_lossy(),
            ])
            .status()
            .context("Failed to run tar")?;
        if !status.success() {
            bail!("tar extraction failed");
        }
        let bin = tmp_dir.join("filepass");
        if !bin.exists() {
            bail!("Extracted archive does not contain 'filepass'");
        }
        Ok(bin)
    }

    #[cfg(target_os = "windows")]
    {
        let ps = format!(
            "Expand-Archive -Path '{}' -DestinationPath '{}' -Force",
            archive_path.display().to_string().replace('\'', "''"),
            tmp_dir.display().to_string().replace('\'', "''")
        );
        let status = Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps])
            .status()
            .context("Failed to extract zip archive")?;
        if !status.success() {
            bail!("Expand-Archive failed");
        }
        let bin = tmp_dir.join("filepass.exe");
        if !bin.exists() {
            bail!("Extracted archive does not contain 'filepass.exe'");
        }
        Ok(bin)
    }
}

fn replace_executable(new_bin: &Path, current_exe: &Path) -> Result<()> {
    #[cfg(not(target_os = "windows"))]
    {
        let exe_dir = current_exe
            .parent()
            .context("Current executable has no parent directory")?;
        let staged = exe_dir.join(".filepass.new");
        fs::copy(new_bin, &staged)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))?;
        }
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("xattr")
                .args(["-d", "com.apple.quarantine", &staged.to_string_lossy()])
                .output();
        }
        fs::rename(&staged, current_exe)
            .with_context(|| format!("Failed to replace {}", current_exe.display()))?;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        let mut backup = PathBuf::from(format!("{}.old", current_exe.display()));
        if backup.exists() && fs::remove_file(&backup).is_err() {
            backup = PathBuf::from(format!("{}.old.{}", current_exe.display(), now_unix_ms()));
        }
        if fs::rename(current_exe, &backup).is_err() {
            backup = PathBuf::from(format!("{}.old.{}", current_exe.display(), now_unix_ms()));
            fs::rename(current_exe, &backup)
                .with_context(|| format!("Failed to move running exe to {}", backup.display()))?;
        }
        if let Err(e) = fs::copy(new_bin, current_exe) {
            let _ = fs::rename(&backup, current_exe);
            return Err(e).context("Failed to copy new filepass.exe into place");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert_eq!(compare_versions("v0.2.0", "v0.1.0"), Ordering::Greater);
        assert_eq!(compare_versions("v0.10.0", "v0.2.0"), Ordering::Greater);
        assert_eq!(compare_versions("v0.3.0", "0.3.0"), Ordering::Equal);
        assert_eq!(compare_versions("v0.1.0", "v0.3.0"), Ordering::Less);
        assert!(should_skip_latest_install("v0.3.0", "0.4.0"));
        assert!(should_skip_latest_install("v0.4.0", "0.4.0"));
        assert!(!should_skip_latest_install("v0.4.1", "0.4.0"));
    }

    #[test]
    fn checksum_parser_verifies_and_rejects() {
        let payload = b"filepass-binary-content";
        let actual_hex = hex::encode(Sha256::digest(payload));
        let ok_cs = format!("{actual_hex}  filepass-aarch64-apple-darwin.tar.gz\n");
        assert!(verify_checksum(payload, "filepass-aarch64-apple-darwin.tar.gz", &ok_cs).is_ok());

        let bad_cs = "0000000000000000000000000000000000000000000000000000000000000000  filepass-aarch64-apple-darwin.tar.gz\n";
        assert!(verify_checksum(payload, "filepass-aarch64-apple-darwin.tar.gz", bad_cs).is_err());
    }
}

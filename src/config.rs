use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use iroh::SecretKey;
use rand::RngCore;

use crate::auth::{
    AuthMode, derive_host_endpoint_id, derive_host_secret_key, format_key, generate_sync_key,
    normalize_key,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Host,
    Peer,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::Host => "host",
            Role::Peer => "peer",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "host" => Ok(Role::Host),
            "peer" => Ok(Role::Peer),
            other => bail!("Invalid FILEPASS_ROLE '{other}' (expected 'host' or 'peer')"),
        }
    }
}

pub const DEFAULT_UPDATE_REPO: &str = "skillpass-id/filepass";

#[derive(Debug, Clone)]
pub struct Config {
    pub key: String,
    pub normalized_key: String,
    pub role: Role,
    pub sync_dir: PathBuf,
    pub device_name: String,
    pub sync_interval_secs: u64,
    pub auth_mode: AuthMode,
    pub update_repo: String,
}

pub fn config_dir() -> Result<PathBuf> {
    if let Ok(override_dir) = std::env::var("FILEPASS_CONFIG_DIR")
        && !override_dir.trim().is_empty()
    {
        return Ok(PathBuf::from(override_dir));
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .context("Could not determine home directory")?;
    Ok(PathBuf::from(home).join(".config").join("filepass"))
}

pub fn default_sync_dir() -> Result<PathBuf> {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .context("Could not determine home directory")?;
    Ok(PathBuf::from(home).join("FilePass"))
}

pub fn default_device_name() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| {
            std::process::Command::new("hostname")
                .arg("-s")
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "filepass-node".to_string())
}

pub fn env_file_path() -> Result<PathBuf> {
    Ok(config_dir()?.join(".env"))
}

pub fn state_file_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("state.json"))
}

pub fn peers_file_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("peers.json"))
}

pub fn peer_snapshots_file_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("peer_snapshots.json"))
}

pub fn dashboard_url_file_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("dashboard_url.txt"))
}

pub fn ui_token_file_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("ui_token"))
}

pub fn permissions_file_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("permissions.json"))
}

pub fn device_key_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("device.key"))
}

pub fn log_file_path() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return Ok(PathBuf::from(home).join("Library").join("Logs").join("filepass.log"));
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(base) = std::env::var("LOCALAPPDATA").or_else(|_| std::env::var("USERPROFILE")) {
            return Ok(PathBuf::from(base).join("FilePass").join("filepass.log"));
        }
    }
    Ok(config_dir()?.join("filepass.log"))
}

pub fn append_log_line(msg: &str) {
    use std::io::Write;
    if let Ok(path) = log_file_path() {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
            let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
            let _ = writeln!(f, "[{ts}] {msg}");
        }
    }
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~"
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home);
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

fn parse_env_file(path: &Path) -> Result<HashMap<String, String>> {
    let mut vars = HashMap::new();
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            vars.insert(k.trim().to_string(), val);
        }
    }
    Ok(vars)
}

impl Config {
    pub fn load() -> Result<Self> {
        let env_path = env_file_path()?;
        let vars = if env_path.exists() {
            parse_env_file(&env_path)?
        } else if std::env::var("FILEPASS_KEY").is_err() {
            bail!(
                "Configuration not found at {}. Run `filepass init` first.",
                env_path.display()
            );
        } else {
            HashMap::new()
        };

        let get = |k: &str| -> Option<String> {
            std::env::var(k)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| vars.get(k).cloned().filter(|v| !v.trim().is_empty()))
        };

        let raw_key = get("FILEPASS_KEY").context("Missing FILEPASS_KEY in .env")?;
        let normalized_key = normalize_key(&raw_key)?;
        let key = format_key(&normalized_key);

        let role = match get("FILEPASS_ROLE") {
            Some(r) => Role::parse(&r)?,
            None => Role::Peer,
        };

        let sync_dir = match get("FILEPASS_SYNC_DIR") {
            Some(p) => expand_tilde(&p),
            None => default_sync_dir()?,
        };

        let device_name = get("FILEPASS_DEVICE_NAME").unwrap_or_else(default_device_name);
        let sync_interval_secs = get("FILEPASS_SYNC_INTERVAL_SECS")
            .unwrap_or_else(|| "15".to_string())
            .parse::<u64>()
            .context("Invalid FILEPASS_SYNC_INTERVAL_SECS")?
            .max(3);

        let auth_mode = match get("FILEPASS_AUTH_MODE").as_deref() {
            Some("skillpass") => AuthMode::SkillPassOAuth {
                issuer: get("SKILLPASS_ISSUER")
                    .unwrap_or_else(|| "https://skillpass.id".to_string()),
                client_id: get("SKILLPASS_CLIENT_ID").unwrap_or_default(),
            },
            _ => AuthMode::PreSharedKey { key: key.clone() },
        };

        let update_repo = get("FILEPASS_UPDATE_REPO")
            .unwrap_or_else(|| DEFAULT_UPDATE_REPO.to_string());

        Ok(Self {
            key,
            normalized_key,
            role,
            sync_dir,
            device_name,
            sync_interval_secs,
            auth_mode,
            update_repo,
        })
    }

    pub fn save_env(&self) -> Result<PathBuf> {
        let dir = config_dir()?;
        self.save_env_to(&dir)
    }

    pub fn save_env_to(&self, dir: &Path) -> Result<PathBuf> {
        fs::create_dir_all(dir)?;
        let env_path = dir.join(".env");

        let content = format!(
            "# FilePass konfiguráció (P2P titkosított fájlszinkron)\n\
             # Másold át a FILEPASS_KEY értéket a többi gépre is!\n\
             FILEPASS_KEY={}\n\
             FILEPASS_ROLE={}\n\
             FILEPASS_SYNC_DIR={}\n\
             FILEPASS_DEVICE_NAME={}\n\
             FILEPASS_SYNC_INTERVAL_SECS={}\n\
             FILEPASS_AUTH_MODE=psk\n\
             FILEPASS_UPDATE_REPO={}\n\
             \n\
             # Jövőbeli SkillPass.ID OAuth belépéshez fenntartva:\n\
             # SKILLPASS_ISSUER=https://skillpass.id\n\
             # SKILLPASS_CLIENT_ID=\n",
            self.key,
            self.role.as_str(),
            self.sync_dir.display(),
            self.device_name,
            self.sync_interval_secs,
            self.update_repo
        );

        let tmp = env_path.with_extension("env.tmp");
        fs::write(&tmp, content)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, &env_path)?;
        Ok(env_path)
    }

    pub fn load_or_create_device_secret(&self) -> Result<SecretKey> {
        if self.role == Role::Host {
            return Ok(derive_host_secret_key(&self.normalized_key));
        }
        let path = device_key_path()?;
        if path.exists() {
            let hex_str = fs::read_to_string(&path)?.trim().to_string();
            let bytes = hex::decode(&hex_str).context("Invalid device.key hex")?;
            let arr: [u8; 32] = bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("device.key must be 32 bytes"))?;
            return Ok(SecretKey::from_bytes(&arr));
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        let tmp = path.with_extension("key.tmp");
        fs::write(&tmp, hex::encode(bytes))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, &path)?;
        Ok(SecretKey::from_bytes(&bytes))
    }
}

#[derive(Debug, Default)]
pub struct PeerStore {
    pub peers: BTreeSet<String>,
}

impl PeerStore {
    pub fn load_for_config(cfg: &Config, self_id: &str) -> Result<Self> {
        Self::load_from_path(&peers_file_path()?, cfg, self_id)
    }

    pub fn load_from_path(path: &Path, cfg: &Config, self_id: &str) -> Result<Self> {
        let mut peers = if path.exists() {
            let raw = fs::read_to_string(path)?;
            serde_json::from_str::<BTreeSet<String>>(&raw).unwrap_or_default()
        } else {
            BTreeSet::new()
        };
        let host_id = derive_host_endpoint_id(&cfg.normalized_key).to_string();
        peers.insert(host_id);
        peers.remove(self_id);
        Ok(Self { peers })
    }

    pub fn merge_and_save_to<'a>(
        &mut self,
        path: &Path,
        ids: impl IntoIterator<Item = &'a str>,
        self_id: &str,
    ) -> Result<bool> {
        let mut changed = false;
        for id in ids {
            if !id.is_empty() && id != self_id && self.peers.insert(id.to_string()) {
                changed = true;
            }
        }
        if changed {
            self.save_to_path(path)?;
        }
        Ok(changed)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(&self.peers)?)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// Applies a new sync key (or generates a fresh one when `raw_key` is `None` or blank),
/// persists `.env` into `dir`, and removes stale peer discovery caches when the key changed.
pub fn apply_new_sync_key_in_dir(
    cfg: &Config,
    raw_key: Option<&str>,
    dir: &Path,
) -> Result<(Config, bool)> {
    let mut next = cfg.clone();
    let trimmed = raw_key.map(str::trim).filter(|s| !s.is_empty());

    if let Some(raw) = trimmed {
        let norm = normalize_key(raw)?;
        next.key = format_key(&norm);
        next.normalized_key = norm;
        next.role = Role::Peer;
    } else {
        let fresh = generate_sync_key();
        let norm = normalize_key(&fresh)?;
        next.key = format_key(&norm);
        next.normalized_key = norm;
        next.role = Role::Host;
    }

    if next.normalized_key == cfg.normalized_key {
        return Ok((next, false));
    }

    if matches!(next.auth_mode, AuthMode::PreSharedKey { .. }) {
        next.auth_mode = AuthMode::PreSharedKey {
            key: next.key.clone(),
        };
    }

    next.save_env_to(dir)?;

    for stale in ["peers.json", "peer_snapshots.json"] {
        if let Err(e) = fs::remove_file(dir.join(stale))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e).with_context(|| format!("Failed to remove stale {stale}"));
        }
    }

    Ok((next, true))
}

/// Applies a new sync key in the active configuration directory.
pub fn apply_new_sync_key(cfg: &Config, raw_key: Option<&str>) -> Result<(Config, bool)> {
    let dir = config_dir()?;
    apply_new_sync_key_in_dir(cfg, raw_key, &dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg(dir: &Path, key: &str) -> Config {
        let norm = normalize_key(key).unwrap();
        let formatted = format_key(&norm);
        Config {
            key: formatted.clone(),
            normalized_key: norm,
            role: Role::Host,
            sync_dir: dir.join("sync"),
            device_name: "test-device".to_string(),
            sync_interval_secs: 15,
            auth_mode: AuthMode::PreSharedKey { key: formatted },
            update_repo: DEFAULT_UPDATE_REPO.to_string(),
        }
    }

    #[test]
    fn apply_new_sync_key_writes_env_and_cleans_stale_peers() {
        let dir = std::env::temp_dir().join(format!(
            "filepass_cfg_key_test_{}",
            crate::state::now_unix_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let cfg = test_cfg(&dir, "FP-AAAA-BBBB-CCCC-DDDD-2222");
        cfg.save_env_to(&dir).unwrap();
        fs::write(dir.join("peers.json"), "[\"old_peer\"]").unwrap();
        fs::write(dir.join("peer_snapshots.json"), "{}").unwrap();

        let (next, changed) =
            apply_new_sync_key_in_dir(&cfg, Some("fp-eeee-ffff-gggg-hhhh-3333"), &dir).unwrap();
        assert!(changed);
        assert_eq!(next.key, "FP-EEEE-FFFF-GGGG-HHHH-3333");
        assert_eq!(next.role, Role::Peer);
        assert!(!dir.join("peers.json").exists());
        assert!(!dir.join("peer_snapshots.json").exists());

        let env_text = fs::read_to_string(dir.join(".env")).unwrap();
        assert!(env_text.contains("FILEPASS_KEY=FP-EEEE-FFFF-GGGG-HHHH-3333"));
        assert!(env_text.contains("FILEPASS_ROLE=peer"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_new_sync_key_noop_when_same_key_and_rejects_invalid() {
        let dir = std::env::temp_dir().join(format!(
            "filepass_cfg_noop_test_{}",
            crate::state::now_unix_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let cfg = test_cfg(&dir, "FP-AAAA-BBBB-CCCC-DDDD-2222");
        cfg.save_env_to(&dir).unwrap();
        fs::write(dir.join("peers.json"), "[\"keep_peer\"]").unwrap();

        let (_, changed) =
            apply_new_sync_key_in_dir(&cfg, Some("fp aaaa bbbb cccc dddd 2222"), &dir).unwrap();
        assert!(!changed);
        assert!(dir.join("peers.json").exists());

        assert!(apply_new_sync_key_in_dir(&cfg, Some("INVALID-KEY"), &dir).is_err());

        let (generated, gen_changed) = apply_new_sync_key_in_dir(&cfg, None, &dir).unwrap();
        assert!(gen_changed);
        assert_eq!(generated.role, Role::Host);
        assert!(generated.key.starts_with("FP-"));

        let _ = fs::remove_dir_all(&dir);
    }
}

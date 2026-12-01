use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use chrono::Local;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

pub const TRASH_DIR_NAME: &str = ".filepass-trash";
pub const PARTIAL_DIR_NAME: &str = ".filepass-partial";
pub const IGNORE_FILE_NAME: &str = ".filepassignore";
const TOMBSTONE_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const PARTIAL_RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryState {
    Present {
        size: u64,
        modified_ms: u64,
        sha256: String,
        updated_at_ms: u64,
    },
    Deleted {
        deleted_at_ms: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DirState {
    Present { updated_at_ms: u64 },
    Deleted { deleted_at_ms: u64 },
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SyncState {
    pub entries: BTreeMap<String, EntryState>,
    #[serde(default)]
    pub dirs: BTreeMap<String, DirState>,
    #[serde(default)]
    pub last_synced_hashes: BTreeMap<String, String>,
    #[serde(default)]
    pub logical_clock_ms: u64,
}

impl SyncState {
    pub fn max_timestamp(&self) -> u64 {
        let entry_max = self
            .entries
            .values()
            .map(|e| match e {
                EntryState::Present { updated_at_ms, .. } => *updated_at_ms,
                EntryState::Deleted { deleted_at_ms } => *deleted_at_ms,
            })
            .max()
            .unwrap_or(0);
        let dir_max = self
            .dirs
            .values()
            .map(|d| match d {
                DirState::Present { updated_at_ms } => *updated_at_ms,
                DirState::Deleted { deleted_at_ms } => *deleted_at_ms,
            })
            .max()
            .unwrap_or(0);
        self.logical_clock_ms.max(entry_max).max(dir_max)
    }

    pub fn observe_timestamp(&mut self, ts: u64) {
        self.logical_clock_ms = self.logical_clock_ms.max(ts);
    }

    pub fn next_timestamp(&mut self) -> u64 {
        let ts = now_unix_ms().max(self.max_timestamp().saturating_add(1));
        self.logical_clock_ms = ts;
        ts
    }

    /// Bumps timestamps on a folder and all files inside it so re-sharing beats stale tombstones.
    pub fn bump_folder_timestamps(&mut self, folder: &str) -> bool {
        let key = crate::permissions::normalize_folder_key(folder);
        if key.is_empty() {
            return false;
        }
        let ts = self.next_timestamp();
        let prefix = format!("{key}/");
        let mut updated = false;
        for (dir, d_state) in &mut self.dirs {
            if (dir == &key || dir.starts_with(&prefix))
                && let DirState::Present { updated_at_ms } = d_state
            {
                *updated_at_ms = ts;
                updated = true;
            }
        }
        for (path, f_state) in &mut self.entries {
            if path.starts_with(&prefix)
                && let EntryState::Present { updated_at_ms, .. } = f_state
            {
                *updated_at_ms = ts;
                updated = true;
            }
        }
        updated
    }

    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("Failed to read state file {}", path.display()))?;
        let parsed = serde_json::from_str(&raw).unwrap_or_default();
        Ok(parsed)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&tmp, json)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }
}

#[derive(Debug, Default, Clone)]
pub struct IgnoreRules {
    patterns: Vec<String>,
}

impl IgnoreRules {
    pub fn load(sync_dir: &Path) -> Self {
        let path = sync_dir.join(IGNORE_FILE_NAME);
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        let patterns = raw
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.replace('\\', "/").trim_start_matches("./").to_string())
            .collect();
        Self { patterns }
    }

    pub fn matches(&self, rel_path: &str) -> bool {
        if should_ignore(rel_path) {
            return true;
        }
        let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
        for pat in &self.patterns {
            if let Some(dir_pat) = pat.strip_suffix('/') {
                if rel_path == dir_pat || rel_path.starts_with(&format!("{dir_pat}/")) {
                    return true;
                }
            } else if let Some(suffix) = pat.strip_prefix('*') {
                if name.ends_with(suffix) || rel_path.ends_with(suffix) {
                    return true;
                }
            } else if let Some(prefix) = pat.strip_suffix('*') {
                if name.starts_with(prefix) || rel_path.starts_with(prefix) {
                    return true;
                }
            } else if rel_path == pat
                || name == pat
                || rel_path.starts_with(&format!("{pat}/"))
            {
                return true;
            }
        }
        false
    }
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn should_ignore(rel_path: &str) -> bool {
    if rel_path.is_empty() || rel_path.contains('\r') {
        return true;
    }
    let first = rel_path.split('/').next().unwrap_or("");
    if first == TRASH_DIR_NAME || first == PARTIAL_DIR_NAME || first == ".git" {
        return true;
    }
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    name == ".DS_Store"
        || name == "Icon\r"
        || name == "Thumbs.db"
        || name == "desktop.ini"
        || name == IGNORE_FILE_NAME
        || name.starts_with("._")
        || name.starts_with("~$")
        || name.ends_with(".filepass_tmp")
        || name.ends_with(".tmp")
        || name.ends_with(".swp")
}

pub fn safe_join(root: &Path, rel: &str) -> Result<PathBuf> {
    if should_ignore(rel) {
        bail!("Ignored or reserved relative path: {rel}");
    }
    let rel_path = Path::new(rel);
    let mut clean = PathBuf::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            _ => bail!("Unsafe relative path rejected: {rel}"),
        }
    }
    if clean.as_os_str().is_empty() {
        bail!("Empty relative path rejected");
    }
    Ok(root.join(clean))
}

pub fn hash_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = fs::File::open(path)
        .with_context(|| format!("Failed to open {} for hashing", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Deletes abandoned `.part` files older than `max_age_ms` in `.filepass-partial/`.
pub fn cleanup_stale_partials(sync_dir: &Path, max_age_ms: u64) {
    let partial_root = sync_dir.join(PARTIAL_DIR_NAME);
    if !partial_root.exists() {
        return;
    }
    let now = now_unix_ms();
    let Ok(rd) = fs::read_dir(&partial_root) else {
        return;
    };
    for entry in rd.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(now);
        if now.saturating_sub(modified_ms) >= max_age_ms {
            let _ = fs::remove_file(path);
        }
    }
}

/// Reconciles `sync_dir` on disk into `state`, re-hashing only when size or mtime changed.
pub fn reconcile_local_dir(sync_dir: &Path, state: &mut SyncState) -> Result<bool> {
    fs::create_dir_all(sync_dir)?;
    cleanup_stale_partials(sync_dir, PARTIAL_RETENTION_MS);

    let ignore = IgnoreRules::load(sync_dir);
    let now = now_unix_ms();
    let effective_now = now.max(state.max_timestamp().saturating_add(1));
    let mut seen = BTreeSet::new();
    let mut seen_dirs = BTreeSet::new();
    let mut changed = false;

    for entry in WalkDir::new(sync_dir)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            name != TRASH_DIR_NAME && name != PARTIAL_DIR_NAME && name != ".git"
        })
        .filter_map(Result::ok)
    {
        let rel = match entry.path().strip_prefix(sync_dir) {
            Ok(p) => p.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };
        if entry.file_type().is_dir() {
            if !rel.is_empty() && !ignore.matches(&rel) {
                seen_dirs.insert(rel.clone());
                if !matches!(state.dirs.get(&rel), Some(DirState::Present { .. })) {
                    state.dirs.insert(
                        rel,
                        DirState::Present {
                            updated_at_ms: effective_now,
                        },
                    );
                    changed = true;
                }
            }
            continue;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        if ignore.matches(&rel) {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let size = meta.len();
        let modified_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        seen.insert(rel.clone());

        let unchanged = matches!(
            state.entries.get(&rel),
            Some(EntryState::Present { size: s, modified_ms: m, .. }) if *s == size && *m == modified_ms
        );
        if unchanged {
            continue;
        }

        let sha256 = hash_file(entry.path())?;
        let new_entry = match state.entries.get(&rel) {
            Some(EntryState::Present {
                sha256: prev_hash,
                updated_at_ms: prev_ts,
                ..
            }) if prev_hash == &sha256 => EntryState::Present {
                size,
                modified_ms,
                sha256,
                updated_at_ms: *prev_ts,
            },
            _ => {
                changed = true;
                let ts = effective_now.max(modified_ms);
                EntryState::Present {
                    size,
                    modified_ms,
                    sha256,
                    updated_at_ms: ts,
                }
            }
        };
        state.entries.insert(rel, new_entry);
    }

    // Mark previously Present files missing from disk as Deleted.
    let existing_keys: Vec<String> = state.entries.keys().cloned().collect();
    for key in existing_keys {
        if !seen.contains(&key)
            && matches!(state.entries.get(&key), Some(EntryState::Present { .. }))
        {
            state.entries.insert(
                key,
                EntryState::Deleted {
                    deleted_at_ms: effective_now,
                },
            );
            changed = true;
        }
    }

    // Mark previously Present dirs missing from disk as Deleted.
    let existing_dir_keys: Vec<String> = state.dirs.keys().cloned().collect();
    for key in existing_dir_keys {
        if !seen_dirs.contains(&key)
            && matches!(state.dirs.get(&key), Some(DirState::Present { .. }))
        {
            state.dirs.insert(
                key,
                DirState::Deleted {
                    deleted_at_ms: effective_now,
                },
            );
            changed = true;
        }
    }

    if changed {
        state.observe_timestamp(effective_now);
        let m = state.max_timestamp();
        state.observe_timestamp(m);
    }

    // Prune very old tombstones to keep state compact.
    state.entries.retain(|_, v| match v {
        EntryState::Deleted { deleted_at_ms } => now.saturating_sub(*deleted_at_ms) < TOMBSTONE_RETENTION_MS,
        EntryState::Present { .. } => true,
    });
    state.dirs.retain(|_, v| match v {
        DirState::Deleted { deleted_at_ms } => now.saturating_sub(*deleted_at_ms) < TOMBSTONE_RETENTION_MS,
        DirState::Present { .. } => true,
    });
    state
        .last_synced_hashes
        .retain(|k, _| state.entries.contains_key(k));

    Ok(changed)
}

/// Saves a local copy of a conflicting file before overwriting with the remote version.
pub fn save_conflict_copy(sync_dir: &Path, rel_path: &str, device_name: &str) -> Result<PathBuf> {
    let source = safe_join(sync_dir, rel_path)?;
    if !source.exists() {
        bail!("Cannot save conflict copy for missing file: {rel_path}");
    }
    let clean_dev: String = device_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let conflict_name = match source.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => {
            format!("{stem} (ütközés - {clean_dev} {stamp}).{ext}")
        }
        _ => format!("{stem} (ütközés - {clean_dev} {stamp})"),
    };
    let dest = source.with_file_name(conflict_name);
    fs::copy(&source, &dest)
        .with_context(|| format!("Failed to copy conflict file to {}", dest.display()))?;
    Ok(dest)
}

/// Safely moves a deleted file into `<sync_dir>/.filepass-trash/<timestamp>/<rel_path>`.
pub fn move_to_trash(sync_dir: &Path, rel_path: &str) -> Result<()> {
    let source = safe_join(sync_dir, rel_path)?;
    if !source.exists() {
        return Ok(());
    }
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let trash_target = sync_dir
        .join(TRASH_DIR_NAME)
        .join(stamp)
        .join(Path::new(rel_path));
    if let Some(parent) = trash_target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(&source, &trash_target)
        .with_context(|| format!("Failed to move {} to trash", source.display()))?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrashItem {
    pub id: String,
    pub stamp: String,
    pub rel_path: String,
    pub size: u64,
}

pub fn list_trash_items(sync_dir: &Path) -> Result<Vec<TrashItem>> {
    let trash_root = sync_dir.join(TRASH_DIR_NAME);
    if !trash_root.exists() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    for entry in WalkDir::new(&trash_root).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() {
            continue;
        }
        let rel_under_trash = match entry.path().strip_prefix(&trash_root) {
            Ok(p) => p.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };
        let Some((stamp, rel_path)) = rel_under_trash.split_once('/') else {
            continue;
        };
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        items.push(TrashItem {
            id: format!("{stamp}/{rel_path}"),
            stamp: stamp.to_string(),
            rel_path: rel_path.to_string(),
            size,
        });
    }
    items.sort_by(|a, b| b.stamp.cmp(&a.stamp).then_with(|| a.rel_path.cmp(&b.rel_path)));
    Ok(items)
}

pub fn restore_from_trash(sync_dir: &Path, stamp: &str, rel_path: &str) -> Result<()> {
    if stamp.is_empty()
        || stamp.contains('/')
        || stamp.contains('\\')
        || stamp.contains("..")
    {
        bail!("Invalid trash timestamp");
    }
    let target = safe_join(sync_dir, rel_path)?;
    let source = sync_dir
        .join(TRASH_DIR_NAME)
        .join(stamp)
        .join(Path::new(rel_path));
    if !source.exists() {
        bail!("Trash file not found: {stamp}/{rel_path}");
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(&source, &target)
        .with_context(|| format!("Failed to restore {} from trash", target.display()))?;
    Ok(())
}

/// Safely removes a directory only if it contains no non-ignored files or subdirectories.
pub fn remove_empty_dir_safely(sync_dir: &Path, rel_dir: &str) -> Result<bool> {
    let dir_path = safe_join(sync_dir, rel_dir)?;
    if !dir_path.exists() {
        return Ok(true);
    }
    if !dir_path.is_dir() {
        return Ok(false);
    }
    let mut ignorable_files = Vec::new();
    for entry in fs::read_dir(&dir_path)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let file_type = entry.file_type()?;
        if file_type.is_dir() || !file_type.is_file() || !should_ignore(&name) {
            return Ok(false);
        }
        ignorable_files.push(entry.path());
    }
    for f in ignorable_files {
        let _ = fs::remove_file(f);
    }
    fs::remove_dir(&dir_path)?;
    Ok(true)
}

/// Searches `.filepass-trash/` for a file matching both `expected_size` and `expected_sha256`.
pub fn find_trashed_file_by_hash(
    sync_dir: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> Option<PathBuf> {
    let trash_root = sync_dir.join(TRASH_DIR_NAME);
    if !trash_root.exists() {
        return None;
    }
    for entry in WalkDir::new(&trash_root).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.len() != expected_size {
            continue;
        }
        if let Ok(hash) = hash_file(entry.path())
            && hash == expected_sha256
        {
            return Some(entry.path().to_path_buf());
        }
    }
    None
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncPlan {
    pub pull_files: Vec<String>,
    pub conflict_files: Vec<String>,
    pub trash_files: Vec<(String, u64)>,
    pub adopt_tombstones: Vec<(String, u64)>,
    pub create_dirs: Vec<String>,
    pub remove_dirs: Vec<(String, u64)>,
    pub adopt_dir_tombstones: Vec<(String, u64)>,
}

/// Computes which files and directories to pull, create, conflict-copy, or trash given a peer's manifest.
pub fn compute_sync_plan(local: &SyncState, remote: &SyncState) -> SyncPlan {
    let mut plan = SyncPlan::default();

    for (path, remote_entry) in &remote.entries {
        if should_ignore(path) {
            continue;
        }
        match (local.entries.get(path), remote_entry) {
            (None, EntryState::Present { .. }) => {
                plan.pull_files.push(path.clone());
            }
            (None, EntryState::Deleted { deleted_at_ms }) => {
                plan.adopt_tombstones.push((path.clone(), *deleted_at_ms));
            }
            (
                Some(EntryState::Present {
                    sha256: l_hash,
                    updated_at_ms: l_ts,
                    ..
                }),
                EntryState::Present {
                    sha256: r_hash,
                    updated_at_ms: r_ts,
                    ..
                },
            ) => {
                if l_hash != r_hash && (*r_ts > *l_ts || (*r_ts == *l_ts && r_hash > l_hash)) {
                    if let Some(base_hash) = local.last_synced_hashes.get(path)
                        && base_hash != l_hash
                        && base_hash != r_hash
                    {
                        plan.conflict_files.push(path.clone());
                    }
                    plan.pull_files.push(path.clone());
                }
            }
            (
                Some(EntryState::Deleted { deleted_at_ms }),
                EntryState::Present { updated_at_ms, .. },
            ) => {
                if updated_at_ms > deleted_at_ms {
                    plan.pull_files.push(path.clone());
                }
            }
            (
                Some(EntryState::Present { updated_at_ms, .. }),
                EntryState::Deleted { deleted_at_ms },
            ) => {
                if deleted_at_ms > updated_at_ms {
                    plan.trash_files.push((path.clone(), *deleted_at_ms));
                }
            }
            (
                Some(EntryState::Deleted { deleted_at_ms: l_del }),
                EntryState::Deleted { deleted_at_ms: r_del },
            ) => {
                if r_del > l_del {
                    plan.adopt_tombstones.push((path.clone(), *r_del));
                }
            }
        }
    }

    for (dir, remote_dir) in &remote.dirs {
        if should_ignore(dir) {
            continue;
        }
        match (local.dirs.get(dir), remote_dir) {
            (None, DirState::Present { .. }) => {
                plan.create_dirs.push(dir.clone());
            }
            (None, DirState::Deleted { deleted_at_ms }) => {
                plan.adopt_dir_tombstones.push((dir.clone(), *deleted_at_ms));
            }
            (Some(DirState::Present { .. }), DirState::Present { .. }) => {}
            (
                Some(DirState::Deleted { deleted_at_ms }),
                DirState::Present { updated_at_ms },
            ) => {
                if updated_at_ms > deleted_at_ms {
                    plan.create_dirs.push(dir.clone());
                }
            }
            (
                Some(DirState::Present { updated_at_ms }),
                DirState::Deleted { deleted_at_ms },
            ) => {
                if deleted_at_ms > updated_at_ms {
                    plan.remove_dirs.push((dir.clone(), *deleted_at_ms));
                }
            }
            (
                Some(DirState::Deleted { deleted_at_ms: l_del }),
                DirState::Deleted { deleted_at_ms: r_del },
            ) => {
                if r_del > l_del {
                    plan.adopt_dir_tombstones.push((dir.clone(), *r_del));
                }
            }
        }
    }

    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("filepass_test_{}_{}", name, now_unix_ms()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reconcile_detects_create_update_and_delete() {
        let dir = temp_dir("reconcile");
        let file_path = dir.join("hello.txt");
        fs::write(&file_path, b"v1").unwrap();

        let mut state = SyncState::default();
        assert!(reconcile_local_dir(&dir, &mut state).unwrap());
        assert!(matches!(state.entries.get("hello.txt"), Some(EntryState::Present { .. })));

        assert!(!reconcile_local_dir(&dir, &mut state).unwrap());

        fs::remove_file(&file_path).unwrap();
        assert!(reconcile_local_dir(&dir, &mut state).unwrap());
        assert!(matches!(state.entries.get("hello.txt"), Some(EntryState::Deleted { .. })));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn trash_and_restore_roundtrip() {
        let dir = temp_dir("trash_restore");
        let sub = dir.join("docs");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("note.md"), b"important").unwrap();

        move_to_trash(&dir, "docs/note.md").unwrap();
        assert!(!sub.join("note.md").exists());

        let items = list_trash_items(&dir).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].rel_path, "docs/note.md");

        restore_from_trash(&dir, &items[0].stamp, &items[0].rel_path).unwrap();
        assert_eq!(fs::read(sub.join("note.md")).unwrap(), b"important");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_join_blocks_traversal_and_trash() {
        let root = Path::new("/tmp/filepass");
        assert!(safe_join(root, "../etc/passwd").is_err());
        assert!(safe_join(root, "/etc/passwd").is_err());
        assert!(safe_join(root, ".filepass-trash/a.txt").is_err());
        assert!(safe_join(root, "~$report.docx").is_err());
        assert!(should_ignore("Icon\r"));
        assert!(should_ignore("sub/Icon\r"));
        assert!(safe_join(root, "Icon\r").is_err());
        assert!(safe_join(root, "photos/img.png").is_ok());
    }

    #[test]
    fn ignore_rules_filter_patterns() {
        let dir = temp_dir("ignore");
        fs::write(dir.join(IGNORE_FILE_NAME), "node_modules/\n*.log\nsecret.txt\n").unwrap();
        let rules = IgnoreRules::load(&dir);
        assert!(rules.matches("node_modules/pkg/a.js"));
        assert!(rules.matches("logs/debug.log"));
        assert!(rules.matches("secret.txt"));
        assert!(!rules.matches("docs/readme.md"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn conflict_detected_when_both_sides_edited() {
        let mut local = SyncState::default();
        local.last_synced_hashes.insert("doc.txt".into(), "base_hash".into());
        local.entries.insert(
            "doc.txt".into(),
            EntryState::Present {
                size: 5,
                modified_ms: 100,
                sha256: "local_edit".into(),
                updated_at_ms: 100,
            },
        );

        let mut remote = SyncState::default();
        remote.entries.insert(
            "doc.txt".into(),
            EntryState::Present {
                size: 6,
                modified_ms: 200,
                sha256: "remote_edit".into(),
                updated_at_ms: 200,
            },
        );

        let plan = compute_sync_plan(&local, &remote);
        assert_eq!(plan.pull_files, vec!["doc.txt"]);
        assert_eq!(plan.conflict_files, vec!["doc.txt"]);
    }

    #[test]
    fn sync_plan_handles_pull_and_trash() {
        let mut local = SyncState::default();
        local.entries.insert(
            "keep.txt".into(),
            EntryState::Present {
                size: 2,
                modified_ms: 10,
                sha256: "aaa".into(),
                updated_at_ms: 100,
            },
        );
        local.entries.insert(
            "remove.txt".into(),
            EntryState::Present {
                size: 2,
                modified_ms: 10,
                sha256: "bbb".into(),
                updated_at_ms: 100,
            },
        );

        let mut remote = SyncState::default();
        remote.entries.insert(
            "keep.txt".into(),
            EntryState::Present {
                size: 2,
                modified_ms: 20,
                sha256: "ccc".into(),
                updated_at_ms: 200,
            },
        );
        remote.entries.insert(
            "remove.txt".into(),
            EntryState::Deleted { deleted_at_ms: 250 },
        );
        remote.entries.insert(
            "new.txt".into(),
            EntryState::Present {
                size: 3,
                modified_ms: 30,
                sha256: "ddd".into(),
                updated_at_ms: 300,
            },
        );

        let plan = compute_sync_plan(&local, &remote);
        assert_eq!(plan.pull_files, vec!["keep.txt", "new.txt"]);
        assert_eq!(plan.trash_files, vec![("remove.txt".into(), 250)]);
    }

    #[test]
    fn should_ignore_blocks_partial_dir() {
        assert!(should_ignore(".filepass-partial/abc123.part"));
        assert!(safe_join(Path::new("/tmp/filepass"), ".filepass-partial/abc.part").is_err());
    }

    #[test]
    fn reconcile_tracks_directories_and_renames() {
        let dir = temp_dir("reconcile_dirs");
        let old_dir = dir.join("old_name");
        fs::create_dir_all(&old_dir).unwrap();
        fs::write(old_dir.join("data.bin"), b"payload").unwrap();

        let mut state = SyncState::default();
        assert!(reconcile_local_dir(&dir, &mut state).unwrap());
        assert!(matches!(state.dirs.get("old_name"), Some(DirState::Present { .. })));

        let new_dir = dir.join("new_name");
        fs::rename(&old_dir, &new_dir).unwrap();
        assert!(reconcile_local_dir(&dir, &mut state).unwrap());
        assert!(matches!(state.dirs.get("old_name"), Some(DirState::Deleted { .. })));
        assert!(matches!(state.dirs.get("new_name"), Some(DirState::Present { .. })));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_plan_handles_dirs_create_and_remove() {
        let mut local = SyncState::default();
        local.dirs.insert("old_dir".into(), DirState::Present { updated_at_ms: 100 });

        let mut remote = SyncState::default();
        remote.dirs.insert("old_dir".into(), DirState::Deleted { deleted_at_ms: 200 });
        remote.dirs.insert("new_dir".into(), DirState::Present { updated_at_ms: 200 });

        let plan = compute_sync_plan(&local, &remote);
        assert_eq!(plan.create_dirs, vec!["new_dir"]);
        assert_eq!(plan.remove_dirs, vec![("old_dir".into(), 200)]);
    }

    #[test]
    fn reconcile_advances_logical_clock_past_future_peer_timestamps() {
        let dir = temp_dir("hlc_clock_skew");
        fs::create_dir_all(dir.join("old")).unwrap();
        fs::write(dir.join("old/video.mp4"), b"big-data").unwrap();

        let mut state = SyncState::default();
        assert!(reconcile_local_dir(&dir, &mut state).unwrap());

        // Simulate receiving a manifest from a peer whose clock is +10 minutes ahead.
        let future_ts = now_unix_ms() + 600_000;
        state.observe_timestamp(future_ts);

        // Now rename the folder locally even though wall clock is 10 min behind peer's timestamp.
        fs::rename(dir.join("old"), dir.join("renamed")).unwrap();
        assert!(reconcile_local_dir(&dir, &mut state).unwrap());

        let old_del = match state.dirs.get("old") {
            Some(DirState::Deleted { deleted_at_ms }) => *deleted_at_ms,
            other => panic!("Expected Deleted dir tombstone for old, got {other:?}"),
        };
        let new_upd = match state.dirs.get("renamed") {
            Some(DirState::Present { updated_at_ms }) => *updated_at_ms,
            other => panic!("Expected Present dir for renamed, got {other:?}"),
        };
        let moved_upd = match state.entries.get("renamed/video.mp4") {
            Some(EntryState::Present { updated_at_ms, .. }) => *updated_at_ms,
            other => panic!("Expected Present file in renamed/, got {other:?}"),
        };
        assert!(old_del > future_ts);
        assert!(new_upd > future_ts);
        assert!(moved_upd > future_ts);

        let _ = fs::remove_dir_all(&dir);
    }
}

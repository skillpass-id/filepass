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
const TOMBSTONE_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;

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

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SyncState {
    pub entries: BTreeMap<String, EntryState>,
}

impl SyncState {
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

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn should_ignore(rel_path: &str) -> bool {
    if rel_path.is_empty() {
        return true;
    }
    let first = rel_path.split('/').next().unwrap_or("");
    if first == TRASH_DIR_NAME || first == ".git" {
        return true;
    }
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    name == ".DS_Store"
        || name == "Thumbs.db"
        || name.starts_with("._")
        || name.ends_with(".filepass_tmp")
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
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Reconciles `sync_dir` on disk into `state`, re-hashing only when size or mtime changed.
pub fn reconcile_local_dir(sync_dir: &Path, state: &mut SyncState) -> Result<bool> {
    fs::create_dir_all(sync_dir)?;
    let now = now_unix_ms();
    let mut seen = BTreeSet::new();
    let mut changed = false;

    for entry in WalkDir::new(sync_dir)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            name != TRASH_DIR_NAME && name != ".git"
        })
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = match entry.path().strip_prefix(sync_dir) {
            Ok(p) => p.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };
        if should_ignore(&rel) {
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
                EntryState::Present {
                    size,
                    modified_ms,
                    sha256,
                    updated_at_ms: now.max(modified_ms),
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
            state.entries.insert(key, EntryState::Deleted { deleted_at_ms: now });
            changed = true;
        }
    }

    // Prune very old tombstones to keep state compact.
    state.entries.retain(|_, v| match v {
        EntryState::Deleted { deleted_at_ms } => now.saturating_sub(*deleted_at_ms) < TOMBSTONE_RETENTION_MS,
        EntryState::Present { .. } => true,
    });

    Ok(changed)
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

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncPlan {
    pub pull_files: Vec<String>,
    pub trash_files: Vec<(String, u64)>,
    pub adopt_tombstones: Vec<(String, u64)>,
}

/// Computes which files we need to pull or move to trash given a peer's manifest.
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

        // Reconcile again with no changes -> false
        assert!(!reconcile_local_dir(&dir, &mut state).unwrap());

        // Delete file -> tombstone
        fs::remove_file(&file_path).unwrap();
        assert!(reconcile_local_dir(&dir, &mut state).unwrap());
        assert!(matches!(state.entries.get("hello.txt"), Some(EntryState::Deleted { .. })));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn trash_preserves_deleted_file() {
        let dir = temp_dir("trash");
        let sub = dir.join("docs");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("note.md"), b"important").unwrap();

        move_to_trash(&dir, "docs/note.md").unwrap();
        assert!(!sub.join("note.md").exists());
        assert!(dir.join(TRASH_DIR_NAME).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_join_blocks_traversal_and_trash() {
        let root = Path::new("/tmp/filepass");
        assert!(safe_join(root, "../etc/passwd").is_err());
        assert!(safe_join(root, "/etc/passwd").is_err());
        assert!(safe_join(root, ".filepass-trash/a.txt").is_err());
        assert!(safe_join(root, "photos/img.png").is_ok());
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
}

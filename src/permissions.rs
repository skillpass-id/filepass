use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum FolderVisibility {
    /// Synced across all peers that share the FilePass key.
    #[default]
    SharedAll,
    /// Strictly local to this machine; never sent to or pulled from peers.
    LocalOnly,
    /// Shared only with the selected peer Endpoint IDs (optionally read-only for some).
    SelectedPeers {
        allowed_peers: Vec<String>,
        #[serde(default)]
        read_only_peers: Vec<String>,
    },
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct FolderPermissions {
    #[serde(default)]
    pub rules: BTreeMap<String, FolderVisibility>,
}

pub fn normalize_folder_key(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_matches('/')
        .to_string()
}

impl FolderPermissions {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("Failed to read permissions file {}", path.display()))?;
        let mut parsed: Self = serde_json::from_str(&raw).unwrap_or_default();
        let normalized: BTreeMap<String, FolderVisibility> = parsed
            .rules
            .into_iter()
            .filter_map(|(k, v)| {
                let norm = normalize_folder_key(&k);
                if norm.is_empty() {
                    None
                } else {
                    Some((norm, v))
                }
            })
            .collect();
        parsed.rules = normalized;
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

    pub fn set_rule(&mut self, folder: &str, visibility: FolderVisibility) {
        let key = normalize_folder_key(folder);
        if key.is_empty() {
            return;
        }
        if visibility == FolderVisibility::SharedAll {
            self.rules.remove(&key);
        } else {
            self.rules.insert(key, visibility);
        }
    }

    /// Longest-prefix folder matching for `rel_path` (e.g. `privat/sub/video.mp4` checks `privat/sub`, then `privat`).
    pub fn rule_for_path(&self, rel_path: &str) -> FolderVisibility {
        let norm = normalize_folder_key(rel_path);
        if norm.is_empty() {
            return FolderVisibility::SharedAll;
        }
        if let Some(rule) = self.rules.get(&norm) {
            return rule.clone();
        }
        let mut cur = norm.as_str();
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if let Some(rule) = self.rules.get(parent) {
                return rule.clone();
            }
            cur = parent;
        }
        FolderVisibility::SharedAll
    }

    pub fn is_local_only(&self, rel_path: &str) -> bool {
        matches!(self.rule_for_path(rel_path), FolderVisibility::LocalOnly)
    }

    pub fn can_peer_read(&self, rel_path: &str, peer_id: &str) -> bool {
        match self.rule_for_path(rel_path) {
            FolderVisibility::SharedAll => true,
            FolderVisibility::LocalOnly => false,
            FolderVisibility::SelectedPeers { allowed_peers, .. } => {
                allowed_peers.iter().any(|p| p == peer_id)
            }
        }
    }

    pub fn can_peer_write(&self, rel_path: &str, peer_id: &str) -> bool {
        match self.rule_for_path(rel_path) {
            FolderVisibility::SharedAll => true,
            FolderVisibility::LocalOnly => false,
            FolderVisibility::SelectedPeers {
                allowed_peers,
                read_only_peers,
            } => {
                allowed_peers.iter().any(|p| p == peer_id)
                    && !read_only_peers.iter().any(|p| p == peer_id)
            }
        }
    }

    /// Returns folder ACL scopes relevant to `peer_id` so the peer mirrors the restriction locally.
    pub fn scopes_for_peer(&self, self_id: &str, peer_id: &str) -> BTreeMap<String, Vec<String>> {
        let mut out = BTreeMap::new();
        for (folder, vis) in &self.rules {
            if let FolderVisibility::SelectedPeers { allowed_peers, .. } = vis
                && allowed_peers.iter().any(|p| p == peer_id)
            {
                let mut peer_allowed = Vec::with_capacity(allowed_peers.len());
                if !self_id.is_empty() {
                    peer_allowed.push(self_id.to_string());
                }
                for p in allowed_peers {
                    if p != peer_id && p != self_id {
                        peer_allowed.push(p.clone());
                    }
                }
                if !peer_allowed.is_empty() {
                    out.insert(folder.clone(), peer_allowed);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_prefix_and_acl_enforcement() {
        let mut perms = FolderPermissions::default();
        perms.set_rule("privat", FolderVisibility::LocalOnly);
        perms.set_rule(
            "partner-only",
            FolderVisibility::SelectedPeers {
                allowed_peers: vec!["peerA".into(), "peerB".into()],
                read_only_peers: vec!["peerB".into()],
            },
        );
        perms.set_rule(
            "privat/shared-sub",
            FolderVisibility::SelectedPeers {
                allowed_peers: vec!["peerA".into()],
                read_only_peers: vec![],
            },
        );

        assert!(perms.can_peer_read("public.txt", "peerX"));
        assert!(perms.can_peer_write("public.txt", "peerX"));

        assert!(perms.is_local_only("privat/video.mp4"));
        assert!(!perms.can_peer_read("privat/video.mp4", "peerA"));

        assert!(perms.can_peer_read("privat/shared-sub/doc.pdf", "peerA"));
        assert!(!perms.can_peer_read("privat/shared-sub/doc.pdf", "peerB"));

        assert!(perms.can_peer_read("partner-only/a.txt", "peerA"));
        assert!(perms.can_peer_write("partner-only/a.txt", "peerA"));
        assert!(perms.can_peer_read("partner-only/a.txt", "peerB"));
        assert!(!perms.can_peer_write("partner-only/a.txt", "peerB"));
        assert!(!perms.can_peer_read("partner-only/a.txt", "peerC"));

        let scopes_a = perms.scopes_for_peer("selfID", "peerA");
        assert_eq!(scopes_a.get("partner-only").unwrap(), &vec!["selfID", "peerB"]);
        assert_eq!(scopes_a.get("privat/shared-sub").unwrap(), &vec!["selfID"]);
        assert!(perms.scopes_for_peer("selfID", "peerC").is_empty());
    }
}

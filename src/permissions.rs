use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::state::{now_unix_ms, should_ignore};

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FolderScopeUpdate {
    pub mode: String,
    #[serde(default)]
    pub allowed_peers: Vec<String>,
    pub updated_at_ms: u64,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct FolderPermissions {
    #[serde(default)]
    pub rules: BTreeMap<String, FolderVisibility>,
    #[serde(default)]
    pub rule_updated_at_ms: BTreeMap<String, u64>,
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
        parsed.rule_updated_at_ms = parsed
            .rule_updated_at_ms
            .into_iter()
            .filter_map(|(k, ts)| {
                let norm = normalize_folder_key(&k);
                if norm.is_empty() {
                    None
                } else {
                    Some((norm, ts))
                }
            })
            .collect();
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

    fn next_rule_timestamp(&self) -> u64 {
        let max_ts = self.rule_updated_at_ms.values().copied().max().unwrap_or(0);
        now_unix_ms().max(max_ts.saturating_add(1))
    }

    pub fn set_rule(&mut self, folder: &str, visibility: FolderVisibility) {
        let ts = self.next_rule_timestamp();
        self.set_rule_at(folder, visibility, ts);
    }

    pub fn set_rule_at(&mut self, folder: &str, visibility: FolderVisibility, ts_ms: u64) {
        let key = normalize_folder_key(folder);
        if key.is_empty() {
            return;
        }
        if visibility == FolderVisibility::SharedAll {
            self.rules.remove(&key);
        } else {
            self.rules.insert(key.clone(), visibility);
        }
        self.rule_updated_at_ms.insert(key, ts_ms);
    }

    /// Moves exact and child rules matching `old_folder` to `new_folder` with fresh timestamps.
    pub fn rename_folder_rule(&mut self, old_folder: &str, new_folder: &str) {
        let old_key = normalize_folder_key(old_folder);
        let new_key = normalize_folder_key(new_folder);
        if old_key.is_empty() || new_key.is_empty() || old_key == new_key {
            return;
        }
        let prefix = format!("{old_key}/");
        let matching_rules: Vec<(String, FolderVisibility)> = self
            .rules
            .iter()
            .filter(|(k, _)| *k == &old_key || k.starts_with(&prefix))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        for (k, vis) in matching_rules {
            self.rules.remove(&k);
            self.rule_updated_at_ms.remove(&k);
            let mapped = if k == old_key {
                new_key.clone()
            } else {
                let suffix = k.strip_prefix(&prefix).unwrap_or("");
                format!("{new_key}/{suffix}")
            };
            self.set_rule(&mapped, vis);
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

    /// Returns timestamped LWW folder permission updates relevant to `peer_id`.
    pub fn scope_updates_for_peer(
        &self,
        self_id: &str,
        peer_id: &str,
    ) -> BTreeMap<String, FolderScopeUpdate> {
        let keys: BTreeSet<&String> = self
            .rules
            .keys()
            .chain(self.rule_updated_at_ms.keys())
            .collect();
        let mut out = BTreeMap::new();
        for k in keys {
            let ts = self.rule_updated_at_ms.get(k).copied().unwrap_or(1);
            match self.rules.get(k) {
                Some(FolderVisibility::LocalOnly) => continue,
                Some(FolderVisibility::SelectedPeers { allowed_peers, .. }) => {
                    if allowed_peers.iter().any(|p| p == peer_id) {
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
                            out.insert(
                                k.clone(),
                                FolderScopeUpdate {
                                    mode: "selected_peers".to_string(),
                                    allowed_peers: peer_allowed,
                                    updated_at_ms: ts,
                                },
                            );
                        }
                    }
                }
                None | Some(FolderVisibility::SharedAll) => {
                    if self.rule_updated_at_ms.contains_key(k) {
                        out.insert(
                            k.clone(),
                            FolderScopeUpdate {
                                mode: "shared_all".to_string(),
                                allowed_peers: Vec::new(),
                                updated_at_ms: ts,
                            },
                        );
                    }
                }
            }
        }
        out
    }

    /// Applies incoming timestamped permission updates, never overriding local `LocalOnly` folders.
    pub fn apply_scope_updates(
        &mut self,
        self_id: &str,
        updates: &BTreeMap<String, FolderScopeUpdate>,
    ) -> bool {
        let mut changed = false;
        for (folder, upd) in updates {
            let key = normalize_folder_key(folder);
            if key.is_empty() || should_ignore(&key) {
                continue;
            }
            if matches!(self.rules.get(&key), Some(FolderVisibility::LocalOnly)) {
                continue;
            }
            let local_ts = self.rule_updated_at_ms.get(&key).copied().unwrap_or(0);
            if upd.updated_at_ms > local_ts {
                if upd.mode == "shared_all" {
                    self.rules.remove(&key);
                    self.rule_updated_at_ms.insert(key, upd.updated_at_ms);
                    changed = true;
                } else if upd.mode == "selected_peers" {
                    let clean: Vec<String> = upd
                        .allowed_peers
                        .iter()
                        .filter(|p| !p.is_empty() && p.as_str() != self_id)
                        .cloned()
                        .collect();
                    if !clean.is_empty() {
                        self.rules.insert(
                            key.clone(),
                            FolderVisibility::SelectedPeers {
                                allowed_peers: clean,
                                read_only_peers: Vec::new(),
                            },
                        );
                        self.rule_updated_at_ms.insert(key, upd.updated_at_ms);
                        changed = true;
                    }
                }
            }
        }
        changed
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

        // Switching a restricted folder back to SharedAll emits an explicit LWW scope update
        // that overrides the previous SelectedPeers rule without ever touching LocalOnly.
        let updates_before = perms.scope_updates_for_peer("selfID", "peerA");
        assert_eq!(updates_before.get("partner-only").unwrap().mode, "selected_peers");
        assert!(!updates_before.contains_key("privat"));

        let mut peer_perms = FolderPermissions::default();
        assert!(peer_perms.apply_scope_updates("peerA", &updates_before));
        assert!(!peer_perms.can_peer_read("partner-only/a.txt", "peerC"));

        // Local privacy on peer is never overridden even if a remote peer tries to push updates.
        peer_perms.set_rule("my-local", FolderVisibility::LocalOnly);
        let mut spoofed = BTreeMap::new();
        spoofed.insert(
            "my-local".into(),
            FolderScopeUpdate {
                mode: "shared_all".into(),
                allowed_peers: vec![],
                updated_at_ms: u64::MAX - 1,
            },
        );
        assert!(!peer_perms.apply_scope_updates("peerA", &spoofed));
        assert!(peer_perms.is_local_only("my-local/x.txt"));

        perms.set_rule("partner-only", FolderVisibility::SharedAll);
        let updates_after = perms.scope_updates_for_peer("selfID", "peerA");
        assert_eq!(updates_after.get("partner-only").unwrap().mode, "shared_all");
        assert!(peer_perms.apply_scope_updates("peerA", &updates_after));
        assert!(peer_perms.can_peer_read("partner-only/a.txt", "peerC"));

        perms.rename_folder_rule("privat", "privat-uj");
        assert!(!perms.is_local_only("privat/video.mp4"));
        assert!(perms.is_local_only("privat-uj/video.mp4"));
        assert!(!perms.can_peer_read("privat-uj/shared-sub/doc.pdf", "peerB"));
    }
}

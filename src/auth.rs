use anyhow::{Result, bail};
use iroh::{EndpointId, SecretKey};
use rand::RngCore;
use sha2::{Digest, Sha256};

const KEY_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// Authentication modes supported or planned by FilePass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthMode {
    /// Pre-shared sync key stored in `.env` (`FILEPASS_KEY`).
    PreSharedKey { key: String },
    /// Future SkillPass.ID OAuth2/OIDC integration (`https://skillpass.id`).
    #[allow(dead_code)]
    SkillPassOAuth { issuer: String, client_id: String },
}

/// Generates a random 100-bit sync key formatted as `FP-XXXX-XXXX-XXXX-XXXX-XXXX`.
pub fn generate_sync_key() -> String {
    let mut raw = [0u8; 20];
    rand::rng().fill_bytes(&mut raw);

    let chars: String = raw
        .iter()
        .map(|b| KEY_ALPHABET[(b & 0x1F) as usize] as char)
        .collect();

    format!(
        "FP-{}-{}-{}-{}-{}",
        &chars[0..4],
        &chars[4..8],
        &chars[8..12],
        &chars[12..16],
        &chars[16..20]
    )
}

/// Normalizes a user-entered sync key by stripping spaces/dashes and uppercasing.
pub fn normalize_key(raw: &str) -> Result<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
        .map(|c| c.to_ascii_uppercase())
        .collect();

    if cleaned.len() < 16 {
        bail!("Sync key is too short (expected at least 16 characters, e.g. FP-XXXX-XXXX-XXXX-XXXX-XXXX)");
    }
    if !cleaned.starts_with("FP") {
        bail!("Sync key must start with 'FP'");
    }
    if !cleaned.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("Sync key contains invalid characters");
    }

    Ok(cleaned)
}

/// Formats a normalized key into `FP-XXXX-...` groups for display and `.env` storage.
pub fn format_key(normalized: &str) -> String {
    let body = normalized.strip_prefix("FP").unwrap_or(normalized);
    let mut out = String::from("FP");
    for chunk in body.as_bytes().chunks(4) {
        out.push('-');
        out.push_str(&String::from_utf8_lossy(chunk));
    }
    out
}

/// Deterministically derives the primary coordinator (`host`) QUIC identity from the sync key.
pub fn derive_host_secret_key(normalized_key: &str) -> SecretKey {
    let mut hasher = Sha256::new();
    hasher.update(b"filepass:v1:host:");
    hasher.update(normalized_key.as_bytes());
    let digest: [u8; 32] = hasher.finalize().into();
    SecretKey::from_bytes(&digest)
}

/// Returns the deterministic `EndpointId` for the room's primary host node.
pub fn derive_host_endpoint_id(normalized_key: &str) -> EndpointId {
    derive_host_secret_key(normalized_key).public()
}

/// Derives the shared room authentication key used in `Hello` / `HelloAck` verification.
pub fn derive_room_auth_key(normalized_key: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"filepass:v1:auth:");
    hasher.update(normalized_key.as_bytes());
    hasher.finalize().into()
}

/// Computes a keyed SHA-256 authentication tag binding role, endpoint IDs, and session nonces.
pub fn compute_hello_mac(
    auth_key: &[u8; 32],
    role_tag: &str,
    sender_id: &str,
    receiver_id: &str,
    nonces: &[u8],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(auth_key);
    hasher.update(b"|");
    hasher.update(role_tag.as_bytes());
    hasher.update(b"|");
    hasher.update(sender_id.as_bytes());
    hasher.update(b"|");
    hasher.update(receiver_id.as_bytes());
    hasher.update(b"|");
    hasher.update(nonces);
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_generation_and_normalization_roundtrip() {
        let key = generate_sync_key();
        assert!(key.starts_with("FP-"));
        assert_eq!(key.len(), 27);

        let norm1 = normalize_key(&key).unwrap();
        let norm2 = normalize_key(&key.to_lowercase().replace('-', " ")).unwrap();
        assert_eq!(norm1, norm2);
        assert_eq!(format_key(&norm1), key);
    }

    #[test]
    fn host_endpoint_id_is_deterministic() {
        let norm = normalize_key("FP-ABCD-EFGH-JKLM-NPQR-2345").unwrap();
        let id1 = derive_host_endpoint_id(&norm);
        let id2 = derive_host_endpoint_id(&norm);
        assert_eq!(id1, id2);
    }

    #[test]
    fn hello_mac_rejects_wrong_key() {
        let k1 = derive_room_auth_key("FPABCDEFGHJKLMNPQR2345");
        let k2 = derive_room_auth_key("FPABCDEFGHJKLMNPQR9999");
        let mac1 = compute_hello_mac(&k1, "hello", "peerA", "peerB", b"nonce123");
        let mac2 = compute_hello_mac(&k2, "hello", "peerA", "peerB", b"nonce123");
        assert_ne!(mac1, mac2);
    }
}

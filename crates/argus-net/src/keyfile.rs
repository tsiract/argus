//! The on-disk node identity: load-or-create the Ed25519 seed at `key_path`.
//!
//! A node's identity is the BLAKE3 hash of its Ed25519 public key (see
//! [`crate::signer`]), so the *same* seed must survive a restart for peers to
//! recognise the node again — a re-derived key would be a brand-new identity.
//! This module persists that seed in one small file (`ARGUS_KEY_PATH`,
//! [`NodeConfig::key_path`](argus_core::config::NodeConfig::key_path)).
//!
//! The file is the 32-byte seed as hex text (matching the `--identity-seed`
//! format), created from OS entropy on first boot and loaded thereafter. On Unix
//! it is written `0600`, because it is a secret: whoever holds it *is* the node.

use std::path::Path;

use argus_core::{ArgusError, Result};

use crate::signer::{ED25519_KEY_BYTES, Ed25519Signer};

/// Load the node's Ed25519 identity from `path`, creating and persisting a fresh
/// random key when the file does not exist.
///
/// This is what gives a node a **stable identity across restarts**: the seed is
/// written once and reloaded on every subsequent boot, so its `NodeId` (and the
/// libp2p `PeerId` derived from the same seed) stay constant and peers can
/// re-dial it. The file holds the 32-byte seed as hex, and is created `0600` on
/// Unix.
///
/// # Errors
/// - [`ArgusError::Io`] if the file exists but cannot be read, or cannot be
///   written when it is missing.
/// - [`ArgusError::Codec`] if the file exists but is not 32 bytes of hex, or if
///   OS entropy is unavailable while minting a new key.
pub fn load_or_create_signer(path: &Path) -> Result<Ed25519Signer> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_seed(&text).map(|seed| Ed25519Signer::from_seed(&seed)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let seed = generate_seed()?;
            persist(path, &seed)?;
            Ok(Ed25519Signer::from_seed(&seed))
        }
        Err(error) => Err(ArgusError::Io(error)),
    }
}

/// Decode a 32-byte seed from the hex text of a key file.
fn parse_seed(text: &str) -> Result<[u8; ED25519_KEY_BYTES]> {
    let bytes = hex::decode(text.trim())
        .map_err(|e| ArgusError::Codec(format!("key file is not hex: {e}")))?;
    bytes.try_into().map_err(|_| {
        ArgusError::Codec(format!(
            "key file must be exactly {ED25519_KEY_BYTES} bytes of hex"
        ))
    })
}

/// Draw a fresh 32-byte seed from OS entropy.
fn generate_seed() -> Result<[u8; ED25519_KEY_BYTES]> {
    let mut seed = [0u8; ED25519_KEY_BYTES];
    getrandom::getrandom(&mut seed)
        .map_err(|e| ArgusError::Io(std::io::Error::other(format!("os entropy: {e}"))))?;
    Ok(seed)
}

/// Write the seed to `path` as hex, creating the parent directory if needed and
/// restricting the file to the owner on Unix.
fn persist(path: &Path, seed: &[u8; ED25519_KEY_BYTES]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let mut text = hex::encode(seed);
    text.push('\n');
    std::fs::write(path, text)?;
    restrict_permissions(path)
}

/// Make the key file owner-only (`0600`) so the secret is not world-readable.
#[cfg(unix)]
fn restrict_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// No-op on platforms without Unix permission bits.
#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::crypto::Signer as _;

    fn temp_path(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!(
            "argus-keyfile-{}-{nanos}-{tag}.key",
            std::process::id()
        ))
    }

    #[test]
    fn creates_then_reloads_a_stable_identity() {
        let path = temp_path("stable");
        let first = load_or_create_signer(&path).expect("create");
        assert!(path.exists(), "the key file is persisted on first use");

        let second = load_or_create_signer(&path).expect("reload");
        assert_eq!(
            first.node_id(),
            second.node_id(),
            "a reloaded key yields the same identity"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn two_files_yield_distinct_identities() {
        let a = temp_path("a");
        let b = temp_path("b");
        let signer_a = load_or_create_signer(&a).expect("a");
        let signer_b = load_or_create_signer(&b).expect("b");
        assert_ne!(signer_a.node_id(), signer_b.node_id());
        let _ = std::fs::remove_file(&a);
        let _ = std::fs::remove_file(&b);
    }

    #[test]
    fn a_malformed_key_file_is_a_codec_error() {
        let path = temp_path("bad");
        std::fs::write(&path, "not hexadecimal").expect("write");
        assert!(matches!(
            load_or_create_signer(&path),
            Err(ArgusError::Codec(_))
        ));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_wrong_length_key_file_is_rejected() {
        let path = temp_path("short");
        std::fs::write(&path, hex::encode([0u8; 16])).expect("write");
        assert!(matches!(
            load_or_create_signer(&path),
            Err(ArgusError::Codec(_))
        ));
        let _ = std::fs::remove_file(&path);
    }
}

//! The key that signs asset and attachment-upload URLs, as
//! apps/server/src/auth/ServerSecretStore.ts keeps it and
//! apps/server/src/auth/PayloadSigner.ts uses it: HMAC-SHA256 over the UTF-8
//! payload, written as unpadded base64url.

use std::{
    io::Write,
    path::{Path, PathBuf},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Both URL kinds share this key, under the original's name.
const KEY_NAME: &str = "asset-access-signing-key";
const KEY_BYTES: usize = 32;

pub fn base64_url_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn base64_url_decode(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text).ok()
}

fn secrets_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("secrets")
}

fn key_path(state_dir: &Path) -> PathBuf {
    secrets_dir(state_dir).join(format!("{KEY_NAME}.bin"))
}

/// Reads the key, creating 32 random bytes the first time. A hard link
/// publishes the fully written temp file, so a concurrent reader never sees a
/// half-written key, and a loser of the race reads the winner's key.
pub fn load_key(state_dir: &Path) -> Result<Vec<u8>, String> {
    let path = key_path(state_dir);
    match std::fs::read(&path) {
        Ok(bytes) if !bytes.is_empty() => return Ok(bytes),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("Failed to read secret {KEY_NAME}: {error}")),
    }

    let dir = secrets_dir(state_dir);
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to secure {KEY_NAME}: {error}"))?;
    restrict(&dir, 0o700);
    let mut key = vec![0_u8; KEY_BYTES];
    getrandom::fill(&mut key)
        .map_err(|error| format!("Failed to generate random bytes for {KEY_NAME}: {error}"))?;

    let temp = dir.join(format!("{KEY_NAME}.bin.{}.tmp", uuid::Uuid::new_v4()));
    let write = || -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&key)?;
        file.sync_all()
    };
    if let Err(error) = write() {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("Failed to persist secret {KEY_NAME}: {error}"));
    }
    restrict(&temp, 0o600);
    let linked = std::fs::hard_link(&temp, &path);
    let _ = std::fs::remove_file(&temp);
    match linked {
        Ok(()) => Ok(key),
        // Another caller published first; its key is the one every URL is signed with.
        Err(_) => std::fs::read(&path).map_err(|error| {
            format!("Failed to read secret {KEY_NAME} after concurrent creation: {error}")
        }),
    }
}

#[cfg(unix)]
fn restrict(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn restrict(_path: &Path, _mode: u32) {}

pub fn sign(state_dir: &Path, payload: &str) -> Result<String, String> {
    let key = load_key(state_dir)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&key)
        .map_err(|error| format!("Failed to load the signing key: {error}"))?;
    mac.update(payload.as_bytes());
    Ok(base64_url_encode(&mac.finalize().into_bytes()))
}

pub fn verify(state_dir: &Path, payload: &str, signature: &str) -> Result<bool, String> {
    let Some(tag) = base64_url_decode(signature) else {
        return Ok(false);
    };
    let key = load_key(state_dir)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&key)
        .map_err(|error| format!("Failed to load the signing key: {error}"))?;
    mac.update(payload.as_bytes());
    Ok(mac.verify_slice(&tag).is_ok())
}

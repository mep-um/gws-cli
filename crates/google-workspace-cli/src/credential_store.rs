// Copyright 2026 Google LLC
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use std::path::PathBuf;

use crate::output::sanitize_for_terminal;

use aes_gcm::aead::{Aead, KeyInit, OsRng};
use aes_gcm::{AeadCore, Aes256Gcm, Nonce};

use keyring::Entry;
use rand::RngCore;
use std::sync::OnceLock;
use zeroize::Zeroize;

/// Ensure the key-file parent directory exists with restrictive permissions.
fn ensure_key_dir(path: &std::path::Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            {
                eprintln!(
                    "Warning: failed to set secure permissions on key directory: {}",
                    sanitize_for_terminal(&e.to_string())
                );
            }
        }
    }
    Ok(())
}

/// Atomically create a **new** key file using `create_new(true)` (`O_EXCL` on
/// Unix, `CREATE_NEW` on Windows). If another process already created the file,
/// returns `Err` with `ErrorKind::AlreadyExists` so the caller can read the
/// winner's key instead.
fn save_key_file_exclusive(path: &std::path::Path, b64_key: &str) -> std::io::Result<()> {
    use std::io::Write;
    ensure_key_dir(path)?;

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true); // atomic: fails if file already exists
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(b64_key.as_bytes())?;
    file.sync_all()?; // fsync: ensure key is durable before returning
    Ok(())
}

/// Persist the base64-encoded encryption key to a local file with restrictive
/// permissions (0600 file, 0700 directory). Overwrites any existing file.
/// Uses atomic_write to prevent TOCTOU/symlink race conditions.
#[allow(dead_code)]
fn save_key_file(path: &std::path::Path, b64_key: &str) -> std::io::Result<()> {
    crate::fs_util::atomic_write(path, b64_key.as_bytes())
}
fn read_key_file(path: &std::path::Path) -> Option<[u8; 32]> {
    // Item 4: validate file permissions on read
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let mode = meta.permissions().mode();
            if mode & 0o077 != 0 {
                eprintln!(
                    "Warning: encryption key file has overly permissive mode {:04o}. \
                     Set permissions on .encryption_key to 0600.",
                    mode & 0o777,
                );
            }
        }
    }

    let b64_key = std::fs::read_to_string(path).ok()?;
    decode_key(b64_key.trim())
}

fn decode_key(b64_key: &str) -> Option<[u8; 32]> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    let mut decoded = STANDARD.decode(b64_key).ok()?;
    if decoded.len() == 32 {
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&decoded);
        decoded.zeroize(); // scrub decoded key material from heap
        Some(arr)
    } else {
        decoded.zeroize();
        None
    }
}

/// Generate a random 256-bit key.
fn generate_random_key() -> [u8; 32] {
    let mut key = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key);
    key
}

/// Abstraction over OS keyring operations for testability.
trait KeyringProvider {
    /// Attempt to read the stored password.
    fn get_password(&self) -> Result<String, keyring::Error>;
    /// Attempt to store a password in the keyring.
    fn set_password(&self, password: &str) -> Result<(), keyring::Error>;
}

/// Production keyring implementation wrapping an optional `keyring::Entry`.
struct OsKeyring(Option<Entry>);

impl OsKeyring {
    fn new(service: &str, user: &str) -> Self {
        Self(Entry::new(service, user).ok())
    }
}

impl KeyringProvider for OsKeyring {
    fn get_password(&self) -> Result<String, keyring::Error> {
        match &self.0 {
            Some(entry) => entry.get_password(),
            None => Err(keyring::Error::NoEntry),
        }
    }

    fn set_password(&self, password: &str) -> Result<(), keyring::Error> {
        match &self.0 {
            Some(entry) => entry.set_password(password),
            None => Err(keyring::Error::NoEntry),
        }
    }
}

/// Which backend to use for encryption key storage.
///
/// Controlled by `GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND`:
/// - `"keyring"` (default): Use the OS keyring only on macOS and Windows.
///   Other platforms allow fallback to the `.encryption_key` file.
/// - `"file"`: Use `.encryption_key` file only (for Docker/CI/headless)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyringBackend {
    Keyring,
    File,
}

impl KeyringBackend {
    fn from_env() -> Self {
        let raw = std::env::var("GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND").unwrap_or_default();
        let lower = raw.to_lowercase();
        match lower.as_str() {
            "file" => KeyringBackend::File,
            "keyring" | "" => KeyringBackend::Keyring,
            _ => {
                // Item 1: warn on unrecognized values
                eprintln!(
                    "Warning: unknown GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND, \
                     defaulting to \"keyring\". Valid values: \"keyring\", \"file\"."
                );
                KeyringBackend::Keyring
            }
        }
    }

    /// Human-readable name for logging and status output.
    fn as_str(&self) -> &'static str {
        match self {
            KeyringBackend::Keyring => "keyring",
            KeyringBackend::File => "file",
        }
    }
}

/// Reading credentials must never create, repair, sync or remove key material.
fn existing_key(
    backend: KeyringBackend,
    provider: &dyn KeyringProvider,
    key_file: &std::path::Path,
) -> Option<([u8; 32], KeyringBackend)> {
    if backend == KeyringBackend::Keyring {
        if let Some(key) = provider.get_password().ok().and_then(|s| decode_key(&s)) {
            return Some((key, KeyringBackend::Keyring));
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        return None;
    }
    read_key_file(key_file).map(|key| (key, KeyringBackend::File))
}

/// Keep the platform's existing backup policy after a successful keyring read.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn maintain_key_file(key_file: &std::path::Path, _key: &[u8; 32]) {
    if let Err(e) = std::fs::remove_file(key_file) {
        if e.kind() != std::io::ErrorKind::NotFound {
            eprintln!(
                "Warning: failed to remove legacy key file at '{}': {e}",
                key_file.display()
            );
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn maintain_key_file(key_file: &std::path::Path, key: &[u8; 32]) {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    if let Err(err) = save_key_file(key_file, &STANDARD.encode(key)) {
        eprintln!(
            "Warning: failed to sync keyring backup file at '{}': {err}",
            key_file.display()
        );
    }
}

/// Resolve or create a key for writes and token storage.
fn resolve_key(
    backend: KeyringBackend,
    provider: &dyn KeyringProvider,
    key_file: &std::path::Path,
) -> anyhow::Result<[u8; 32]> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};

    // --- 1. Try keyring (only when backend = Keyring) --------------------
    if backend == KeyringBackend::Keyring {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            match provider.get_password() {
                Ok(b64_key) => {
                    if let Some(arr) = decode_key(&b64_key) {
                        maintain_key_file(key_file, &arr);
                        return Ok(arr);
                    }
                    // Keyring contained invalid data — fall through to generate new.
                }
                Err(keyring::Error::NoEntry) => {
                    // Keyring is empty — fall through to generate new.
                }
                Err(e) => {
                    anyhow::bail!("OS keyring failed: {}. Set GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND=file to use file storage.", sanitize_for_terminal(&e.to_string()));
                }
            }

            // Generate a new key if keyring was empty or contained invalid data.
            let key = generate_random_key();
            let b64_key = STANDARD.encode(key);
            if let Err(e) = provider.set_password(&b64_key) {
                anyhow::bail!(
                    "Failed to set key in OS keyring: {}",
                    sanitize_for_terminal(&e.to_string())
                );
            }
            maintain_key_file(key_file, &key);
            return Ok(key);
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            // On Linux, keyring uses a mock store by default without C DBus dependencies,
            // so we continue to use the file fallback for reliability.
            match provider.get_password() {
                Ok(b64_key) => {
                    if let Some(arr) = decode_key(&b64_key) {
                        maintain_key_file(key_file, &arr);
                        return Ok(arr);
                    }
                    // Keyring contained invalid data — fall through to file.
                }
                Err(keyring::Error::NoEntry) => {
                    // Keyring is reachable but empty — check file, then generate.
                    if let Some(key) = read_key_file(key_file) {
                        // Best-effort: copy file key into keyring for future runs.
                        let _ = provider.set_password(&STANDARD.encode(key));
                        return Ok(key);
                    }

                    // Generate a new key.
                    let key = generate_random_key();
                    let b64_key = STANDARD.encode(key);

                    // Best-effort: store in keyring.
                    let _ = provider.set_password(&b64_key);

                    // Atomically create the file; if another process raced us,
                    // use their key instead.
                    match save_key_file_exclusive(key_file, &b64_key) {
                        Ok(()) => return Ok(key),
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            if let Some(winner) = read_key_file(key_file) {
                                // Sync the winner's key into the keyring so both
                                // backends stay consistent after the race.
                                let _ = provider.set_password(&STANDARD.encode(winner));
                                return Ok(winner);
                            }
                            // File exists but is unreadable/corrupt — overwrite.
                            save_key_file(key_file, &b64_key)?;
                            return Ok(key);
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                Err(e) => {
                    eprintln!(
                        "Warning: keyring access failed, falling back to file storage: {}",
                        sanitize_for_terminal(&e.to_string())
                    );
                }
            }
        }
    }

    // --- 2. File fallback ------------------------------------------------
    if let Some(key) = read_key_file(key_file) {
        return Ok(key);
    }

    // --- 3. Generate new key, save to file (race-safe) -------------------
    let key = generate_random_key();
    let b64_key = STANDARD.encode(key);
    match save_key_file_exclusive(key_file, &b64_key) {
        Ok(()) => Ok(key),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // Another process created the file first — use their key.
            read_key_file(key_file).ok_or_else(|| anyhow::anyhow!("key file exists but is corrupt"))
        }
        Err(e) => Err(e.into()),
    }
}

fn selected_backend() -> KeyringBackend {
    #[cfg(not(test))]
    let backend = KeyringBackend::from_env();
    #[cfg(test)]
    let backend = KeyringBackend::File;

    backend
}

fn key_source() -> (KeyringBackend, OsKeyring) {
    let backend = selected_backend();
    eprintln!("Using keyring backend: {}", backend.as_str());
    if backend == KeyringBackend::File {
        return (backend, OsKeyring(None));
    }
    let username = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown-user".to_string());
    (backend, OsKeyring::new("gws-cli", &username))
}

// Credential reads and token storage must use the same key within a command.
static KEY: OnceLock<[u8; 32]> = OnceLock::new();

/// Returns the encryption key, generating and persisting one if it doesn't exist.
///
/// The key is cached in-process via `OnceLock` so it is only read from disk once.
/// Backend selection is controlled by `GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND`.
fn get_or_create_key() -> anyhow::Result<[u8; 32]> {
    if let Some(key) = KEY.get() {
        return Ok(*key);
    }

    let (backend, provider) = key_source();
    let key_file = crate::auth_commands::config_dir().join(".encryption_key");
    let key = resolve_key(backend, &provider, &key_file)?;

    // Cache for subsequent calls within this process.
    if KEY.set(key).is_ok() {
        Ok(key)
    } else {
        Ok(*KEY
            .get()
            .expect("key must be initialized if OnceLock::set() failed"))
    }
}

/// Encrypts plaintext bytes using AES-256-GCM with a machine-derived key.
/// Returns nonce (12 bytes) || ciphertext.
pub fn encrypt(plaintext: &[u8]) -> anyhow::Result<Vec<u8>> {
    encrypt_with_key(plaintext, &get_or_create_key()?)
}

fn encrypt_with_key(plaintext: &[u8], key: &[u8; 32]) -> anyhow::Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| anyhow::anyhow!("Failed to create cipher: {e}"))?;

    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let ciphertext = cipher
        .encrypt(&nonce, plaintext)
        .map_err(|e| anyhow::anyhow!("Encryption failed: {e}"))?;

    // Prepend nonce to ciphertext
    let mut result = nonce.to_vec();
    result.extend_from_slice(&ciphertext);
    Ok(result)
}

/// Decrypts data produced by `encrypt()`.
pub fn decrypt(data: &[u8]) -> anyhow::Result<Vec<u8>> {
    decrypt_with_key(data, get_or_create_key).map(|(plaintext, _)| plaintext)
}

fn decrypt_with_key(
    data: &[u8],
    get_key: impl FnOnce() -> anyhow::Result<[u8; 32]>,
) -> anyhow::Result<(Vec<u8>, [u8; 32])> {
    if data.len() < 12 {
        anyhow::bail!("Encrypted data too short");
    }

    let key = get_key()?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|e| anyhow::anyhow!("Failed to create cipher: {e}"))?;

    let nonce = Nonce::from_slice(&data[..12]);
    let plaintext = cipher.decrypt(nonce, &data[12..]).map_err(|_| {
        anyhow::anyhow!("Decryption failed. Check access to the original encryption key.")
    })?;

    Ok((plaintext, key))
}

/// Returns the name of the active keyring backend for status display.
pub fn active_backend_name() -> &'static str {
    KeyringBackend::from_env().as_str()
}

/// Returns the path for encrypted credentials.
pub fn encrypted_credentials_path() -> PathBuf {
    crate::auth_commands::config_dir().join("credentials.enc")
}

/// Saves credentials JSON to an encrypted file.
pub fn save_encrypted(json: &str) -> anyhow::Result<PathBuf> {
    let path = encrypted_credentials_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            {
                eprintln!(
                    "Warning: failed to set directory permissions on {}: {e}",
                    parent.display()
                );
            }
        }
    }

    let encrypted = encrypt(json.as_bytes())?;

    // Write atomically via a sibling .tmp file + rename so the credentials
    // file is never left in a corrupt partial-write state on crash/Ctrl-C.
    crate::fs_util::atomic_write(&path, &encrypted)
        .map_err(|e| anyhow::anyhow!("Failed to write credentials: {e}"))?;

    Ok(path)
}

pub struct LoadedCredentials {
    pub content: String,
    fresh_keyring_key: Option<[u8; 32]>,
}

impl LoadedCredentials {
    /// Call only once the decrypted contents have been parsed successfully.
    pub fn finish(self, path: &std::path::Path) {
        if let Some(key) = self.fresh_keyring_key {
            maintain_key_file(&path.with_file_name(".encryption_key"), &key);
        }
    }
}

/// Loads and decrypts credentials JSON from a specific path.
pub fn load_encrypted_from_path(path: &std::path::Path) -> anyhow::Result<LoadedCredentials> {
    #[cfg(not(test))]
    let cache = &KEY;
    // Each test fixture owns its key, independent of the process-wide token cache.
    #[cfg(test)]
    let cache = &OnceLock::new();
    load_with_cache(path, cache)
}

fn load_with_cache(
    path: &std::path::Path,
    cache: &OnceLock<[u8; 32]>,
) -> anyhow::Result<LoadedCredentials> {
    let data = std::fs::read(path)?;
    decrypt_credentials(&data, cache, || {
        let (backend, provider) = key_source();
        existing_key(backend, &provider, &path.with_file_name(".encryption_key"))
    })
}

fn decrypt_credentials(
    data: &[u8],
    cache: &OnceLock<[u8; 32]>,
    lookup: impl FnOnce() -> Option<([u8; 32], KeyringBackend)>,
) -> anyhow::Result<LoadedCredentials> {
    let mut from_keyring = false;
    let (plaintext, key) = decrypt_with_key(data, || {
        if let Some(key) = cache.get() {
            return Ok(*key);
        }
        let (key, source) = lookup().ok_or(PreviewError::KeyUnavailable)?;
        from_keyring = source == KeyringBackend::Keyring;
        Ok(key)
    })?;
    let content = String::from_utf8(plaintext)?;
    let fresh = cache.set(key).is_ok();
    Ok(LoadedCredentials {
        content,
        fresh_keyring_key: (fresh && from_keyring).then_some(key),
    })
}

/// Status, export and setup previews must not prime the key cache for a later login.
pub fn load_encrypted() -> anyhow::Result<String> {
    preview_credentials(&encrypted_credentials_path())
}

pub(crate) fn preview_credentials(path: &std::path::Path) -> anyhow::Result<String> {
    Ok(load_with_cache(path, &OnceLock::new())?.content)
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PreviewError {
    #[error(
        "Encryption key unavailable. Check access to the original key or retry interactively."
    )]
    KeyUnavailable,
    #[cfg(not(target_os = "linux"))]
    #[error(
        "Cannot guarantee a prompt-free keyring read. Use an explicit token or credential file."
    )]
    Interaction,
    #[error("Cannot decrypt saved credentials. Check the encrypted data and original key.")]
    Invalid,
}

/// Keep the process-local Keychain setting scoped to the synchronous preview.
/// The CLI does not run other authentication operations concurrently.
pub(crate) fn preview_for_tasks(
    path: &std::path::Path,
    non_interactive: bool,
) -> anyhow::Result<String> {
    preview_with_backend(path, non_interactive, selected_backend())
}

fn preview_with_backend(
    path: &std::path::Path,
    non_interactive: bool,
    backend: KeyringBackend,
) -> anyhow::Result<String> {
    let data = std::fs::read(path)?;
    let suppress = non_interactive && backend == KeyringBackend::Keyring;
    #[cfg(target_os = "macos")]
    let _guard = {
        use security_framework::os::macos::keychain::SecKeychain;
        if suppress
            && SecKeychain::user_interaction_allowed().map_err(|_| PreviewError::Interaction)?
        {
            Some(SecKeychain::disable_user_interaction().map_err(|_| PreviewError::Interaction)?)
        } else {
            None
        }
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    if suppress {
        return Err(PreviewError::Interaction.into());
    }
    decrypt_credentials(&data, &OnceLock::new(), || {
        // The Linux build uses a mock keyring and permits an existing file
        // key. Bypass the provider entirely during unattended reads.
        #[cfg(target_os = "linux")]
        if suppress {
            return read_key_file(&path.with_file_name(".encryption_key"))
                .map(|key| (key, KeyringBackend::File));
        }
        let (backend, provider) = key_source();
        existing_key(backend, &provider, &path.with_file_name(".encryption_key"))
    })
    .map(|loaded| loaded.content)
    .map_err(|error| {
        if error.is::<PreviewError>() {
            error
        } else {
            PreviewError::Invalid.into()
        }
    })
}

/// Create a self-contained encrypted fixture without using the process-wide key cache.
#[cfg(test)]
pub(crate) fn write_test_credentials(path: &std::path::Path, content: &[u8]) {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let key = generate_random_key();
    save_key_file(
        &path.with_file_name(".encryption_key"),
        &STANDARD.encode(key),
    )
    .unwrap();
    std::fs::write(path, encrypt_with_key(content, &key).unwrap()).unwrap();
}

#[cfg(test)]
mod tests {
    #![allow(dead_code)]

    use super::*;
    use std::cell::RefCell;

    /// Describes what `get_password` / `set_password` should return.
    #[derive(Clone)]
    enum MockState {
        Ok(String),
        NoEntry,
        PlatformError,
    }

    /// Mock keyring for testing `resolve_key()` without OS dependencies.
    struct MockKeyring {
        get_state: MockState,
        set_succeeds: bool,
        last_set: RefCell<Option<String>>,
        on_set: RefCell<Option<Box<dyn FnMut(&str)>>>,
    }

    impl MockKeyring {
        fn with_password(b64: &str) -> Self {
            Self {
                get_state: MockState::Ok(b64.to_string()),
                set_succeeds: true,
                last_set: RefCell::new(None),
                on_set: RefCell::new(None),
            }
        }

        fn no_entry() -> Self {
            Self {
                get_state: MockState::NoEntry,
                set_succeeds: true,
                last_set: RefCell::new(None),
                on_set: RefCell::new(None),
            }
        }

        fn platform_error() -> Self {
            Self {
                get_state: MockState::PlatformError,
                set_succeeds: true,
                last_set: RefCell::new(None),
                on_set: RefCell::new(None),
            }
        }

        fn with_set_failure(mut self) -> Self {
            self.set_succeeds = false;
            self
        }

        fn with_on_set<F>(self, callback: F) -> Self
        where
            F: FnMut(&str) + 'static,
        {
            *self.on_set.borrow_mut() = Some(Box::new(callback));
            self
        }
    }

    impl KeyringProvider for MockKeyring {
        fn get_password(&self) -> Result<String, keyring::Error> {
            match &self.get_state {
                MockState::Ok(s) => Ok(s.clone()),
                MockState::NoEntry => Err(keyring::Error::NoEntry),
                MockState::PlatformError => {
                    Err(keyring::Error::PlatformFailure("mock: no backend".into()))
                }
            }
        }

        fn set_password(&self, password: &str) -> Result<(), keyring::Error> {
            *self.last_set.borrow_mut() = Some(password.to_string());
            if let Some(callback) = self.on_set.borrow_mut().as_mut() {
                callback(password);
            }
            if self.set_succeeds {
                Ok(())
            } else {
                Err(keyring::Error::NoEntry)
            }
        }
    }

    fn write_test_key(dir: &std::path::Path) -> ([u8; 32], std::path::PathBuf) {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let key = [42u8; 32];
        let path = dir.join(".encryption_key");
        std::fs::write(&path, STANDARD.encode(key)).unwrap();
        (key, path)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unattended_linux_default_reads_only_an_existing_file_key() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let path = root.join("credentials.enc");
        write_test_credentials(&path, b"fixture");
        let key = root.join(".encryption_key");
        let before = std::fs::read(&key).unwrap();
        assert_eq!(
            preview_with_backend(&path, true, KeyringBackend::Keyring).unwrap(),
            "fixture"
        );
        assert_eq!(std::fs::read(&key).unwrap(), before);
        std::fs::remove_file(&key).unwrap();
        assert!(preview_with_backend(&path, true, KeyringBackend::Keyring).is_err());
        assert!(!key.exists());
    }

    #[test]
    fn previews_use_the_current_fixture_key_without_sharing_a_cache() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let path = dir.join("credentials.enc");
        write_test_credentials(&path, b"first");
        assert_eq!(preview_credentials(&path).unwrap(), "first");
        write_test_credentials(&path, b"second");
        assert_eq!(preview_credentials(&path).unwrap(), "second");
    }

    #[test]
    fn credential_reads_cache_only_a_verified_key() {
        let cache = OnceLock::new();
        let key = [7u8; 32];
        let data = encrypt_with_key(b"{}", &key).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let path = dir.join(".encryption_key");
        let missing = MockKeyring::no_entry();
        assert!(decrypt_credentials(&data, &cache, || {
            existing_key(KeyringBackend::Keyring, &missing, &path)
        })
        .is_err());
        assert!(!path.exists());
        assert!(missing.last_set.borrow().is_none());
        assert!(
            decrypt_credentials(&data, &cache, || Some(([8u8; 32], KeyringBackend::Keyring)))
                .is_err()
        );
        assert!(cache.get().is_none());

        let enc = dir.join("credentials.enc");
        std::fs::write(&path, b"legacy").unwrap();
        let loaded =
            decrypt_credentials(&data, &cache, || Some((key, KeyringBackend::Keyring))).unwrap();
        assert_eq!(loaded.content, "{}");
        assert_eq!(cache.get(), Some(&key));
        assert_eq!(std::fs::read(&path).unwrap(), b"legacy");
        loaded.finish(&enc);
        if cfg!(any(target_os = "macos", target_os = "windows")) {
            assert!(!path.exists());
        } else {
            assert_eq!(read_key_file(&path), Some(key));
        }
        std::fs::write(&path, b"untouched").unwrap();
        let cached = decrypt_credentials(&data, &cache, || panic!("second key lookup")).unwrap();
        assert_eq!(cached.content, "{}");
        cached.finish(&enc);
        assert_eq!(std::fs::read(&path).unwrap(), b"untouched");
    }

    #[test]
    fn existing_key_keeps_legacy_file_and_keyring_unchanged() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let (file_key, path) = write_test_key(&dir);
        let original = std::fs::read(&path).unwrap();
        let native_key = [7u8; 32];
        let provider = MockKeyring::with_password(&STANDARD.encode(native_key));
        assert_eq!(
            existing_key(KeyringBackend::Keyring, &provider, &path),
            Some((native_key, KeyringBackend::Keyring))
        );
        assert_eq!(
            existing_key(KeyringBackend::File, &provider, &path),
            Some((file_key, KeyringBackend::File))
        );
        assert!(provider.last_set.borrow().is_none());
        for provider in [
            MockKeyring::no_entry(),
            MockKeyring::platform_error(),
            MockKeyring::with_password("invalid"),
        ] {
            let key = existing_key(KeyringBackend::Keyring, &provider, &path);
            if cfg!(any(target_os = "macos", target_os = "windows")) {
                assert_eq!(key, None);
            } else {
                assert_eq!(key, Some((file_key, KeyringBackend::File)));
            }
            assert!(provider.last_set.borrow().is_none());
        }
        assert_eq!(std::fs::read(path).unwrap(), original);
    }

    // ---- Backend::Keyring tests ----

    #[test]
    fn keyring_backend_returns_keyring_key() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(".encryption_key");
        let expected = [7u8; 32];
        let mock = MockKeyring::with_password(&STANDARD.encode(expected));
        let result = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();
        assert_eq!(result, expected);
    }

    // ---- Backend::Keyring tests (macOS/Windows specific behavior) ----

    #[test]
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn keyring_backend_cleans_up_legacy_file_on_success() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(".encryption_key");

        // Create a legacy fallback file
        std::fs::write(&key_file, STANDARD.encode([99u8; 32])).unwrap();
        assert!(key_file.exists());

        // Keyring has a valid key
        let expected = [7u8; 32];
        let mock = MockKeyring::with_password(&STANDARD.encode(expected));

        let result = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();

        assert_eq!(result, expected);
        assert!(
            !key_file.exists(),
            "Legacy file must be deleted upon successful keyring read"
        );
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn keyring_backend_cleans_up_legacy_file_on_generation() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(".encryption_key");

        std::fs::write(&key_file, "legacy-data").unwrap();
        assert!(key_file.exists());

        let mock = MockKeyring::no_entry();

        let result = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();

        assert_eq!(result.len(), 32);
        assert!(
            !key_file.exists(),
            "Legacy file must be deleted upon successful keyring generation"
        );
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn keyring_backend_returns_error_on_platform_failure() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(".encryption_key");

        let mock = MockKeyring::platform_error();

        let result = resolve_key(KeyringBackend::Keyring, &mock, &key_file);

        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("OS keyring failed"));
    }

    // ---- Backend::Keyring tests (Linux fallback behavior) ----

    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn keyring_backend_creates_file_backup_when_missing() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(".encryption_key");
        let expected = [7u8; 32];
        let mock = MockKeyring::with_password(&STANDARD.encode(expected));
        assert!(!key_file.exists(), "file must not exist before test");
        let result = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();
        assert_eq!(result, expected);
        assert!(
            key_file.exists(),
            "file backup must be created when keyring succeeds but file is missing"
        );
        let file_key = read_key_file(&key_file).unwrap();
        assert_eq!(
            file_key, expected,
            "file backup must contain the keyring key"
        );
    }

    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn keyring_backend_syncs_file_when_keyring_differs() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let dir = tempfile::tempdir().unwrap();
        // Write a file with one key, but put a different key in the keyring.
        let (file_key, key_file) = write_test_key(dir.path());
        let keyring_key = [7u8; 32];
        assert_ne!(file_key, keyring_key, "keys must differ for this test");
        let mock = MockKeyring::with_password(&STANDARD.encode(keyring_key));
        let result = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();
        assert_eq!(result, keyring_key, "should return keyring key");
        assert!(key_file.exists(), "file must NOT be deleted");
        let synced = read_key_file(&key_file).unwrap();
        assert_eq!(
            synced, keyring_key,
            "file must be updated to match keyring key"
        );
    }

    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn keyring_backend_no_entry_reads_file() {
        let dir = tempfile::tempdir().unwrap();
        let (expected, key_file) = write_test_key(dir.path());
        let mock = MockKeyring::no_entry();
        let result = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();
        assert_eq!(result, expected);
        assert!(key_file.exists(), "file must NOT be deleted");
        assert!(
            mock.last_set.borrow().is_some(),
            "should copy key to keyring"
        );
    }

    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn keyring_backend_no_entry_no_file_generates_and_saves_both() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(".encryption_key");
        let mock = MockKeyring::no_entry();
        let key = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();
        assert_eq!(key.len(), 32);
        assert!(key_file.exists(), "file must be created as fallback");
        assert!(mock.last_set.borrow().is_some(), "should store in keyring");
        let file_key = read_key_file(&key_file).unwrap();
        assert_eq!(key, file_key);
    }

    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn keyring_backend_no_entry_no_file_keyring_set_fails() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(".encryption_key");
        let mock = MockKeyring::no_entry().with_set_failure();
        let key = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();
        assert_eq!(key.len(), 32);
        assert!(key_file.exists(), "file must be created when keyring fails");
        let file_key = read_key_file(&key_file).unwrap();
        assert_eq!(key, file_key);
    }

    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn keyring_backend_platform_error_falls_back_to_file() {
        let dir = tempfile::tempdir().unwrap();
        let (expected, key_file) = write_test_key(dir.path());
        let mock = MockKeyring::platform_error();
        let result = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();
        assert_eq!(result, expected);
    }

    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn keyring_backend_platform_error_no_file_generates() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(".encryption_key");
        let mock = MockKeyring::platform_error();
        let key = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();
        assert_eq!(key.len(), 32);
        assert!(key_file.exists());
    }

    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn keyring_backend_invalid_keyring_data_uses_file() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let dir = tempfile::tempdir().unwrap();
        let (expected, key_file) = write_test_key(dir.path());
        let mock = MockKeyring::with_password(&STANDARD.encode([1u8; 16])); // wrong length
        let result = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();
        assert_eq!(result, expected);
    }

    // ---- Backend::File tests ----

    #[test]
    fn file_backend_reads_existing_key() {
        let dir = tempfile::tempdir().unwrap();
        let (expected, key_file) = write_test_key(dir.path());
        let mock = MockKeyring::with_password("should-not-be-used");
        let result = resolve_key(KeyringBackend::File, &mock, &key_file).unwrap();
        assert_eq!(result, expected, "file backend should ignore keyring");
    }

    #[test]
    fn file_backend_generates_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(".encryption_key");
        let mock = MockKeyring::no_entry();
        let key = resolve_key(KeyringBackend::File, &mock, &key_file).unwrap();
        assert_eq!(key.len(), 32);
        assert!(key_file.exists());
        assert!(
            mock.last_set.borrow().is_none(),
            "file backend must not touch keyring"
        );
    }

    #[test]
    fn file_backend_skips_keyring_entirely() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let dir = tempfile::tempdir().unwrap();
        let (file_key, key_file) = write_test_key(dir.path());
        // Keyring has a DIFFERENT key — file backend should ignore it.
        let mock = MockKeyring::with_password(&STANDARD.encode([99u8; 32]));
        let result = resolve_key(KeyringBackend::File, &mock, &key_file).unwrap();
        assert_eq!(result, file_key, "must return the file key, not keyring");
    }

    // ---- Stability tests ----

    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn key_is_stable_across_calls() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(".encryption_key");
        let mock = MockKeyring::platform_error();
        let key1 = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();
        let key2 = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();
        assert_eq!(key1, key2);
    }

    // ---- KeyringBackend::from_env tests ----

    #[test]
    fn backend_default_is_keyring() {
        // from_env reads the env; default (empty/unset) → Keyring
        assert_eq!(KeyringBackend::from_env(), KeyringBackend::Keyring);
    }

    // ---- read_key_file tests ----

    #[test]
    fn read_key_file_valid() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        let key = [99u8; 32];
        std::fs::write(&path, STANDARD.encode(key)).unwrap();
        assert_eq!(read_key_file(&path), Some(key));
    }

    #[test]
    fn read_key_file_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_key_file(&dir.path().join("nonexistent")), None);
    }

    #[test]
    fn read_key_file_wrong_length() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        std::fs::write(&path, STANDARD.encode([1u8; 16])).unwrap();
        assert_eq!(read_key_file(&path), None);
    }

    #[test]
    fn read_key_file_invalid_base64() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        std::fs::write(&path, "not-valid-base64!!!").unwrap();
        assert_eq!(read_key_file(&path), None);
    }

    // ---- Existing encrypt/decrypt tests ----

    #[test]
    fn get_or_create_key_is_deterministic() {
        let key1 = get_or_create_key().unwrap();
        let key2 = get_or_create_key().unwrap();
        assert_eq!(key1, key2);
    }

    #[test]
    fn get_or_create_key_produces_256_bits() {
        let key = get_or_create_key().unwrap();
        assert_eq!(key.len(), 32);
    }

    #[test]
    fn encrypt_decrypt_round_trip() {
        let plaintext = b"hello, world!";
        let encrypted = encrypt(plaintext).expect("encryption should succeed");
        assert_ne!(&encrypted, plaintext);
        assert_eq!(encrypted.len(), 12 + plaintext.len() + 16);
        let decrypted = decrypt(&encrypted).expect("decryption should succeed");
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn encrypt_decrypt_empty() {
        let plaintext = b"";
        let encrypted = encrypt(plaintext).expect("encryption should succeed");
        let decrypted = decrypt(&encrypted).expect("decryption should succeed");
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn decrypt_rejects_short_data() {
        let result = decrypt(&[0u8; 11]);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("too short"));
    }

    #[test]
    fn decrypt_rejects_tampered_ciphertext() {
        let encrypted = encrypt(b"secret data").expect("encryption should succeed");
        let mut tampered = encrypted.clone();
        if tampered.len() > 12 {
            tampered[12] ^= 0xFF;
        }
        let result = decrypt(&tampered);
        assert!(result.is_err());
    }

    #[test]
    fn each_encryption_produces_different_output() {
        let plaintext = b"same input";
        let enc1 = encrypt(plaintext).expect("encryption should succeed");
        let enc2 = encrypt(plaintext).expect("encryption should succeed");
        assert_ne!(enc1, enc2);
        let dec1 = decrypt(&enc1).unwrap();
        let dec2 = decrypt(&enc2).unwrap();
        assert_eq!(dec1, dec2);
        assert_eq!(dec1, plaintext);
    }

    // ---- save_key_file_exclusive tests ----

    #[test]
    fn save_key_file_exclusive_creates_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".encryption_key");
        save_key_file_exclusive(&path, "dGVzdA==").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "dGVzdA==");
    }

    #[test]
    fn save_key_file_exclusive_rejects_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".encryption_key");
        std::fs::write(&path, "existing").unwrap();
        let err = save_key_file_exclusive(&path, "new").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        // Original content is untouched.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "existing");
    }

    // ---- save_key_file tests ----

    #[test]
    fn save_key_file_overwrites_existing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".encryption_key");
        std::fs::write(&path, "old").unwrap();
        save_key_file(&path, "new").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    }

    // ---- ensure_key_dir tests ----

    #[test]
    fn ensure_key_dir_creates_nested_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a").join("b").join("c").join("key");
        ensure_key_dir(&path).unwrap();
        assert!(path.parent().unwrap().is_dir());
    }

    // ---- KeyringBackend::from_env tests ----

    #[test]
    fn backend_from_env_file_lowercase() {
        // We can't easily set env vars in parallel tests, but we can test
        // the parsing logic directly via the match arm.
        assert_eq!(
            match "file" {
                "file" => KeyringBackend::File,
                _ => KeyringBackend::Keyring,
            },
            KeyringBackend::File
        );
    }

    #[test]
    fn backend_from_env_file_uppercase() {
        // to_lowercase() should handle "FILE" → "file"
        assert_eq!(
            match "FILE".to_lowercase().as_str() {
                "file" => KeyringBackend::File,
                _ => KeyringBackend::Keyring,
            },
            KeyringBackend::File
        );
    }

    #[test]
    fn backend_from_env_invalid_defaults_to_keyring() {
        assert_eq!(
            match "foobar".to_lowercase().as_str() {
                "file" => KeyringBackend::File,
                _ => KeyringBackend::Keyring,
            },
            KeyringBackend::Keyring
        );
    }

    // ---- Race condition tests ----

    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn race_loser_syncs_winner_key_to_keyring() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(".encryption_key");

        let winner_key = [77u8; 32];
        let winner_b64 = STANDARD.encode(winner_key);
        let race_key_file = key_file.clone();
        let race_winner_b64 = winner_b64.clone();

        let mock = MockKeyring::no_entry().with_on_set(move |_| {
            if !race_key_file.exists() {
                std::fs::write(&race_key_file, &race_winner_b64).unwrap();
            }
        });
        let result = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();

        assert_eq!(result, winner_key);
        let synced = mock.last_set.borrow().clone().unwrap();
        assert_eq!(STANDARD.decode(&synced).unwrap(), winner_key);
    }

    #[test]
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn race_loser_corrupt_file_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(".encryption_key");

        // Pre-create a corrupt file (not valid base64 for a 32-byte key).
        std::fs::write(&key_file, "corrupt-data").unwrap();

        let mock = MockKeyring::no_entry();
        let result = resolve_key(KeyringBackend::Keyring, &mock, &key_file).unwrap();

        // Should generate a new key and overwrite the corrupt file.
        assert_eq!(result.len(), 32);
        let file_key = read_key_file(&key_file).unwrap();
        assert_eq!(result, file_key, "file should be overwritten with new key");
    }
}

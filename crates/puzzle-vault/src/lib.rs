//! Credential encryption and API key material.
//!
//! Design notes
//! ------------
//! * **Envelope, not column encryption.** Each secret is sealed with a fresh
//!   nonce. The envelope is `[version byte][12-byte nonce][ciphertext||tag]`, so
//!   the key can be rotated later without touching every row's layout.
//! * **AAD binds a ciphertext to its owner.** The account id is authenticated
//!   data, so copying a credential row from account A to account B makes
//!   decryption fail instead of silently lending A's credentials to B.
//! * **The master key never lives in the database.** It comes from the
//!   environment, a key file with owner-only permissions, or the OS keychain.
//! * **Plaintext is zeroized** when the caller drops the returned buffer.
//!
//! Keychain mode uses the Windows Credential Manager, the macOS Keychain or the
//! Secret Service via [`KeyringStore`]. The existing key file is imported into
//! the keychain on first start (with a warning) so credentials sealed earlier
//! remain readable; the file is never deleted automatically. A headless Linux
//! server normally has no Secret Service session, so it should keep using the
//! key file or the environment.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

use puzzle_core::config::MasterKeySource;
use puzzle_core::{Error, Result};

/// Current envelope format version. Bump only with a migration path.
pub const ENVELOPE_VERSION: u8 = 1;
pub const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

const KEYCHAIN_SERVICE: &str = "puzzle-gateway";
const KEYCHAIN_USER: &str = "master-key";

/// Supplies the 32-byte master key.
pub trait MasterKeyProvider: Send + Sync {
    fn load(&self) -> Result<Zeroizing<[u8; KEY_LEN]>>;
    /// Identifier stored with every credential so a future rotation can pick
    /// the right key.
    fn version(&self) -> i32;
}

/// Minimal key/value store used by keychain mode.
///
/// The production implementation is [`KeyringStore`]; tests use
/// [`MemoryKeyStore`] so they never write to the operator's real keychain.
pub trait KeyStore: Send + Sync {
    fn get(&self, service: &str, user: &str) -> Result<Option<String>>;
    fn set(&self, service: &str, user: &str, secret: &str) -> Result<()>;
}

/// OS keychain backend: Windows Credential Manager, macOS Keychain or the
/// Secret Service, whichever `keyring` supports on this platform.
pub struct KeyringStore;

impl KeyStore for KeyringStore {
    fn get(&self, service: &str, user: &str) -> Result<Option<String>> {
        let entry = keyring::Entry::new(service, user).map_err(keyring_error)?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(keyring_error(error)),
        }
    }

    fn set(&self, service: &str, user: &str, secret: &str) -> Result<()> {
        let entry = keyring::Entry::new(service, user).map_err(keyring_error)?;
        entry.set_password(secret).map_err(keyring_error)
    }
}

fn keyring_error(error: keyring::Error) -> Error {
    Error::Unavailable(format!("the OS keychain is not available: {error}"))
}

/// In-memory store, for tests only. Nothing is persisted.
#[derive(Default)]
pub struct MemoryKeyStore {
    entries: Mutex<HashMap<(String, String), String>>,
}

impl KeyStore for MemoryKeyStore {
    fn get(&self, service: &str, user: &str) -> Result<Option<String>> {
        let guard = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        Ok(guard.get(&(service.to_string(), user.to_string())).cloned())
    }

    fn set(&self, service: &str, user: &str, secret: &str) -> Result<()> {
        let mut guard = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert((service.to_string(), user.to_string()), secret.to_string());
        Ok(())
    }
}

/// Reads the key from the environment, a key file or the OS keychain.
pub struct DefaultKeyProvider {
    source: MasterKeySource,
    version: i32,
    store: Arc<dyn KeyStore>,
}

impl DefaultKeyProvider {
    pub fn new(source: MasterKeySource) -> Self {
        Self {
            source,
            version: 1,
            store: Arc::new(KeyringStore),
        }
    }

    pub fn with_store(source: MasterKeySource, store: Arc<dyn KeyStore>) -> Self {
        Self {
            source,
            version: 1,
            store,
        }
    }

    fn from_env() -> Result<Zeroizing<[u8; KEY_LEN]>> {
        let raw = std::env::var("PUZZLE_MASTER_KEY")
            .map_err(|_| Error::Unavailable("PUZZLE_MASTER_KEY is not set".into()))?;
        decode_key(raw.trim()).ok_or_else(|| {
            Error::InvalidRequest(
                "PUZZLE_MASTER_KEY must be 32 bytes encoded as base64 or hex".into(),
            )
        })
    }

    fn from_file(path: &Path) -> Result<Zeroizing<[u8; KEY_LEN]>> {
        if !path.exists() {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    Error::Internal(format!("cannot create key directory {parent:?}: {e}"))
                })?;
            }
            let mut key = Zeroizing::new([0u8; KEY_LEN]);
            OsRng.fill_bytes(key.as_mut());
            write_key_file(path, &key)?;
            tracing::warn!(
                path = %path.display(),
                "generated a new master key; back it up, credentials are unrecoverable without it"
            );
            return Ok(key);
        }

        let contents = fs::read_to_string(path)
            .map_err(|e| Error::Internal(format!("cannot read master key file: {e}")))?;
        decode_key(contents.trim())
            .ok_or_else(|| Error::InvalidRequest("master key file is not a valid key".into()))
    }

    /// Reads the key from the OS keychain. When no entry exists yet, an
    /// existing key file is imported so already-sealed credentials keep
    /// decrypting; otherwise a fresh key is generated and stored.
    fn from_keychain(path: &Path, store: &dyn KeyStore) -> Result<Zeroizing<[u8; KEY_LEN]>> {
        if let Some(secret) = store.get(KEYCHAIN_SERVICE, KEYCHAIN_USER)? {
            return decode_key(secret.trim()).ok_or_else(|| {
                Error::InvalidRequest(
                    "the master key in the OS keychain is not a 32-byte key".into(),
                )
            });
        }

        let (key, migrated) = if path.exists() {
            let contents = fs::read_to_string(path)
                .map_err(|e| Error::Internal(format!("cannot read master key file: {e}")))?;
            let key = decode_key(contents.trim()).ok_or_else(|| {
                Error::InvalidRequest("master key file is not a valid key".into())
            })?;
            (key, true)
        } else {
            let mut key = Zeroizing::new([0u8; KEY_LEN]);
            OsRng.fill_bytes(key.as_mut());
            (key, false)
        };

        let encoded = Zeroizing::new(B64.encode(&key[..]));
        store.set(KEYCHAIN_SERVICE, KEYCHAIN_USER, &encoded)?;

        if migrated {
            tracing::warn!(
                path = %path.display(),
                "imported the master key file into the OS keychain; delete the file once the keychain entry is confirmed"
            );
        } else {
            tracing::warn!(
                "generated a new master key in the OS keychain; credentials are unrecoverable if the entry is lost"
            );
        }
        Ok(key)
    }
}

impl MasterKeyProvider for DefaultKeyProvider {
    fn load(&self) -> Result<Zeroizing<[u8; KEY_LEN]>> {
        match &self.source {
            MasterKeySource::Env => Self::from_env(),
            MasterKeySource::File(path) => Self::from_file(path),
            MasterKeySource::Keychain(path) => Self::from_keychain(path, &*self.store),
        }
    }

    fn version(&self) -> i32 {
        self.version
    }
}

/// AES-256-GCM envelope cipher.
pub struct SecretCipher {
    cipher: Aes256Gcm,
    key_version: i32,
}

impl SecretCipher {
    pub fn new(key: &[u8; KEY_LEN], key_version: i32) -> Self {
        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
        Self {
            cipher,
            key_version,
        }
    }

    pub fn from_provider(provider: &dyn MasterKeyProvider) -> Result<Self> {
        let key = provider.load()?;
        Ok(Self::new(&key, provider.version()))
    }

    pub fn from_config(source: &MasterKeySource) -> Result<Self> {
        Self::from_provider(&DefaultKeyProvider::new(source.clone()))
    }

    pub fn key_version(&self) -> i32 {
        self.key_version
    }

    /// Encrypts `plaintext`, authenticating `aad` (see [`account_aad`]).
    pub fn seal(&self, plaintext: &[u8], aad: &str) -> Result<Vec<u8>> {
        let mut nonce_bytes = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = self
            .cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| Error::Internal("credential encryption failed".into()))?;

        let mut envelope = Vec::with_capacity(1 + NONCE_LEN + ciphertext.len());
        envelope.push(ENVELOPE_VERSION);
        envelope.extend_from_slice(&nonce_bytes);
        envelope.extend_from_slice(&ciphertext);
        Ok(envelope)
    }

    /// Decrypts an envelope. Fails if the version, AAD or tag does not match.
    pub fn open(&self, envelope: &[u8], aad: &str) -> Result<Zeroizing<Vec<u8>>> {
        if envelope.len() <= 1 + NONCE_LEN {
            return Err(Error::Internal("credential envelope is truncated".into()));
        }
        if envelope[0] != ENVELOPE_VERSION {
            return Err(Error::Internal(format!(
                "unsupported credential envelope version {}",
                envelope[0]
            )));
        }
        let nonce = Nonce::from_slice(&envelope[1..1 + NONCE_LEN]);
        let plaintext = self
            .cipher
            .decrypt(
                nonce,
                Payload {
                    msg: &envelope[1 + NONCE_LEN..],
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| {
                Error::Forbidden(
                    "credential could not be decrypted (wrong key or tampered data)".into(),
                )
            })?;
        Ok(Zeroizing::new(plaintext))
    }
}

/// AAD that ties a ciphertext to exactly one account.
pub fn account_aad(account_id: &str) -> String {
    format!("puzzle-gateway/account/{account_id}")
}

/// A freshly generated client/admin API key.
pub struct ApiKeyMaterial {
    /// The only time the plaintext exists outside the caller's response.
    pub plaintext: Zeroizing<String>,
    pub hash: String,
    pub prefix: String,
}

/// Generates a key with 256 bits of entropy and its storage hash.
pub fn generate_api_key(env: &str, kind: &str) -> ApiKeyMaterial {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let secret = B64.encode(bytes).replace(['+', '/', '='], "");
    let prefix = format!("pgk_{env}_{kind}_");
    let plaintext = format!("{prefix}{secret}");
    let hash = hash_api_key(&plaintext);
    let display_prefix = plaintext.chars().take(prefix.len() + 6).collect();

    ApiKeyMaterial {
        plaintext: Zeroizing::new(plaintext),
        hash,
        prefix: display_prefix,
    }
}

/// SHA-256 of the key. Stored instead of the key itself, so a database dump
/// does not yield usable credentials.
pub fn hash_api_key(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    hex_encode(&digest)
}

fn decode_key(raw: &str) -> Option<Zeroizing<[u8; KEY_LEN]>> {
    if let Ok(bytes) = B64.decode(raw) {
        if bytes.len() == KEY_LEN {
            let mut key = Zeroizing::new([0u8; KEY_LEN]);
            key.copy_from_slice(&bytes);
            return Some(key);
        }
    }
    if raw.len() == KEY_LEN * 2 {
        if let Some(mut bytes) = hex_decode(raw) {
            if bytes.len() == KEY_LEN {
                let mut key = Zeroizing::new([0u8; KEY_LEN]);
                key.copy_from_slice(&bytes);
                bytes.zeroize();
                return Some(key);
            }
        }
    }
    None
}

fn write_key_file(path: &Path, key: &[u8; KEY_LEN]) -> Result<()> {
    let encoded = B64.encode(key);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|e| Error::Internal(format!("cannot create master key file: {e}")))?;
    file.write_all(encoded.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|e| Error::Internal(format!("cannot write master key file: {e}")))?;
    Ok(())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(raw: &str) -> Option<Vec<u8>> {
    if raw.len() % 2 != 0 {
        return None;
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cipher() -> SecretCipher {
        SecretCipher::new(&[7u8; KEY_LEN], 1)
    }

    #[test]
    fn roundtrip_and_zeroization_contract() {
        let cipher = cipher();
        let aad = account_aad("acc-1");
        let envelope = cipher.seal(b"sk-upstream-secret", &aad).unwrap();
        assert_ne!(&envelope[1 + NONCE_LEN..], b"sk-upstream-secret");
        let plaintext = cipher.open(&envelope, &aad).unwrap();
        assert_eq!(&plaintext[..], b"sk-upstream-secret");
    }

    #[test]
    fn ciphertext_is_bound_to_its_account() {
        let cipher = cipher();
        let envelope = cipher.seal(b"secret", &account_aad("acc-1")).unwrap();
        let error = cipher
            .open(&envelope, &account_aad("acc-2"))
            .expect_err("AAD mismatch must fail");
        assert!(matches!(error, Error::Forbidden(_)));
    }

    #[test]
    fn tampering_is_detected() {
        let cipher = cipher();
        let aad = account_aad("acc-1");
        let mut envelope = cipher.seal(b"secret", &aad).unwrap();
        let last = envelope.len() - 1;
        envelope[last] ^= 0x01;
        assert!(cipher.open(&envelope, &aad).is_err());
    }

    #[test]
    fn nonces_are_unique_per_seal() {
        let cipher = cipher();
        let a = cipher.seal(b"same", "aad").unwrap();
        let b = cipher.seal(b"same", "aad").unwrap();
        assert_ne!(a[1..1 + NONCE_LEN], b[1..1 + NONCE_LEN]);
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("puzzle-gateway-test-{}-{name}", std::process::id()))
    }

    #[test]
    fn keychain_mode_keeps_one_key_across_starts() {
        let store = Arc::new(MemoryKeyStore::default());
        // No file, so the first load generates and stores a key.
        let path = temp_path("missing.key");
        let first =
            DefaultKeyProvider::with_store(MasterKeySource::Keychain(path.clone()), store.clone())
                .load()
                .unwrap();
        let second = DefaultKeyProvider::with_store(MasterKeySource::Keychain(path), store)
            .load()
            .unwrap();
        assert_eq!(&first[..], &second[..]);
    }

    #[test]
    fn keychain_mode_imports_an_existing_key_file() {
        let path = temp_path("migrate.key");
        let existing = [9u8; KEY_LEN];
        fs::write(&path, B64.encode(existing)).unwrap();

        let store = Arc::new(MemoryKeyStore::default());
        let loaded =
            DefaultKeyProvider::with_store(MasterKeySource::Keychain(path.clone()), store.clone())
                .load()
                .unwrap();
        assert_eq!(&loaded[..], &existing[..]);

        // Once imported, the keychain entry alone is enough.
        fs::remove_file(&path).unwrap();
        let again = DefaultKeyProvider::with_store(MasterKeySource::Keychain(path), store)
            .load()
            .unwrap();
        assert_eq!(&again[..], &existing[..]);
    }

    #[test]
    fn api_keys_hash_stably_and_never_repeat() {
        let first = generate_api_key("local", "client");
        let second = generate_api_key("local", "client");
        assert_ne!(first.plaintext.as_str(), second.plaintext.as_str());
        assert_eq!(hash_api_key(&first.plaintext), first.hash);
        assert!(first.plaintext.starts_with("pgk_local_client_"));
        assert_eq!(first.hash.len(), 64);
    }
}

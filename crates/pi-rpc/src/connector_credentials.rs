//! Host-only connector credentials, stored in the operating system's keyring.
//!
//! The caller supplies the same absolute GPUI data root to the GUI and broker.
//! It must use one stable spelling for that root; this module never resolves or
//! creates application directories, and never falls back to files.

#[cfg(test)]
mod refresh_tests;
mod token;

pub use token::parse_token;

use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path};

const SERVICE: &str = "gentle-shell-gpui.connectors.v1";
// CRED_MAX_CREDENTIAL_BLOB_SIZE: Windows validates the binary secret's bytes.
const MAX_SECRET_BYTES: usize = 5 * 512;

/// The complete connector login, stored together in one keyring item.
/// Deliberately does not implement Debug or Display.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Expiry as seconds since the Unix epoch.
    pub expires_at: u64,
}

/// Errors contain no credential values or underlying platform error strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageError {
    InvalidRoot,
    TooLarge,
    Corrupt,
    Unavailable,
    RefreshFailed,
}

fn lock(root: &Path, name: &str) -> Result<std::fs::File, StorageError> {
    namespace(root)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(name))
        .map_err(|_| StorageError::Unavailable)?;
    file.lock().map_err(|_| StorageError::Unavailable)?;
    Ok(file)
}

fn revision_of(file: &mut std::fs::File) -> Result<u64, StorageError> {
    use std::io::{Read, Seek};
    file.rewind().map_err(|_| StorageError::Unavailable)?;
    let mut value = String::new();
    file.read_to_string(&mut value)
        .map_err(|_| StorageError::Unavailable)?;
    if value.is_empty() {
        Ok(0)
    } else {
        value.parse().map_err(|_| StorageError::Unavailable)
    }
}

fn set_revision(file: &mut std::fs::File, next: u64) -> Result<(), StorageError> {
    use std::io::{Seek, Write};
    file.rewind().map_err(|_| StorageError::Unavailable)?;
    write!(file, "{next}").map_err(|_| StorageError::Unavailable)?;
    file.set_len(next.to_string().len() as u64)
        .map_err(|_| StorageError::Unavailable)
}

// Reserve under the store lock. Never report a disk failure after committing
// the keyring change. A rejected mutation must not supersede a pending refresh.
fn mutate<T>(
    file: &mut std::fs::File,
    op: impl FnOnce() -> Result<T, StorageError>,
) -> Result<T, StorageError> {
    let before = revision_of(file)?;
    set_revision(
        file,
        before.checked_add(1).ok_or(StorageError::Unavailable)?,
    )?;
    match op() {
        Ok(value) => Ok(value),
        Err(error) => {
            set_revision(file, before)?;
            Err(error)
        }
    }
}

/// Sign-in generation: changes on login or disconnect, not token rotation.
pub fn revision(root: &Path) -> Result<u64, StorageError> {
    revision_of(&mut lock(root, ".connectors-store.lock")?)
}

/// Save a sign-in only if no other process changed the login while it ran.
pub fn write_if_unchanged(
    root: &Path,
    expected: u64,
    credentials: &Credentials,
) -> Result<(), StorageError> {
    let mut guard = lock(root, ".connectors-store.lock")?;
    if revision_of(&mut guard)? != expected {
        return Err(StorageError::Unavailable);
    }
    let store = CredentialStore::new(root)?;
    mutate(&mut guard, || store.write(credentials))
}

/// Serialize a short credential-store mutation across host processes.
pub fn with_store<T>(
    root: &Path,
    op: impl FnOnce(&CredentialStore) -> Result<T, StorageError>,
) -> Result<T, StorageError> {
    let mut guard = lock(root, ".connectors-store.lock")?;
    let store = CredentialStore::new(root)?;
    mutate(&mut guard, || op(&store))
}

fn now() -> Option<u64> {
    Some(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs(),
    )
}

fn refresh_at(endpoint: &str, saved: &Credentials) -> Option<Credentials> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(std::time::Duration::from_secs(20)))
        .build()
        .into();
    let mut response = agent
        .post(endpoint)
        .send_form([
            ("grant_type", "refresh_token"),
            ("client_id", saved.client_id.as_str()),
            ("refresh_token", saved.refresh_token.as_str()),
            ("resource", gentle_core::connectors::RESOURCE),
        ])
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()
        .ok()?;
    parse_token(
        &body,
        saved.client_id.clone(),
        Some(&saved.refresh_token),
        now()?,
    )
}

fn refresh_checked(
    root: &Path,
    store: &CredentialStore,
    at: u64,
    refresh: impl FnOnce(&Credentials) -> Option<Credentials>,
) -> Result<Option<Credentials>, StorageError> {
    // Reading a current login doesn't need writable app data. Recheck after
    // acquiring the refresh lock: another process may already have renewed it.
    let login = store.read()?;
    if login.as_ref().is_none_or(|saved| saved.expires_at > at) {
        return Ok(login);
    }
    let _refresh = lock(root, ".connectors-refresh.lock")?;
    let (saved, revision) = {
        let mut guard = lock(root, ".connectors-store.lock")?;
        let Some(saved) = store.read()? else {
            return Ok(None);
        };
        if saved.expires_at > at {
            return Ok(Some(saved));
        }
        (saved, revision_of(&mut guard)?)
    };
    let result = refresh(&saved);
    let mut guard = lock(root, ".connectors-store.lock")?;
    let current = store.read()?;
    if revision_of(&mut guard)? != revision || current.as_ref() != Some(&saved) {
        return Ok(current.filter(|login| login.expires_at > at));
    }
    let renewed = result.ok_or(StorageError::RefreshFailed)?;
    // The store lock and comparison above protect this rotation. Keep the
    // login generation so the same session can use its advertised tools.
    store.write(&renewed)?;
    Ok(Some(renewed))
}

/// Read the host credential afresh and renew an expired token on use.
pub fn current(root: &Path) -> Result<Option<Credentials>, StorageError> {
    let store = CredentialStore::new(root)?;
    refresh_checked(
        root,
        &store,
        now().ok_or(StorageError::RefreshFailed)?,
        |saved| refresh_at(gentle_core::connectors::TOKEN, saved),
    )
}

/// A single installation-scoped native keyring entry.
pub struct CredentialStore {
    entry: keyring::Entry,
}

fn namespace(root: &Path) -> Result<String, StorageError> {
    if !root.is_absolute() || root.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(StorageError::InvalidRoot);
    }
    let hash = digest(&SHA256, root.as_os_str().as_encoded_bytes());
    let mut name = String::with_capacity(64);
    use std::fmt::Write as _;
    for byte in hash.as_ref() {
        write!(&mut name, "{byte:02x}").map_err(|_| StorageError::InvalidRoot)?;
    }
    Ok(name)
}

fn validate_secret_size(size: usize, windows: bool) -> Result<(), StorageError> {
    if windows && size > MAX_SECRET_BYTES {
        Err(StorageError::TooLarge)
    } else {
        Ok(())
    }
}

// Credential Manager defaults to enterprise roaming; keep this login on its host.
fn windows_modifiers() -> std::collections::HashMap<&'static str, &'static str> {
    std::collections::HashMap::from([("persistence", "Local")])
}

impl CredentialStore {
    /// Open the entry for a GPUI data root, without accessing any other home.
    pub fn new(data_root: &Path) -> Result<Self, StorageError> {
        let user = namespace(data_root)?;
        // Do not silently use the v1 crate's generic Unix store on other OSes.
        if !cfg!(any(
            target_os = "windows",
            target_os = "macos",
            target_os = "linux"
        )) {
            return Err(StorageError::Unavailable);
        }
        let entry = if cfg!(windows) {
            keyring::Entry::store_status()
                .as_ref()
                .map_err(|_| StorageError::Unavailable)?;
            let inner =
                keyring_core::Entry::new_with_modifiers(SERVICE, &user, &windows_modifiers())
                    .map_err(|_| StorageError::Unavailable)?;
            keyring::Entry { inner }
        } else {
            keyring::Entry::new(SERVICE, &user).map_err(|_| StorageError::Unavailable)?
        };
        Ok(Self { entry })
    }

    /// Read a record, distinguishing an absent item from an inaccessible store.
    pub fn read(&self) -> Result<Option<Credentials>, StorageError> {
        match self.entry.get_secret() {
            Ok(bytes) => {
                let credentials: Credentials =
                    serde_json::from_slice(&bytes).map_err(|_| StorageError::Corrupt)?;
                if credentials.client_id.trim().is_empty()
                    || credentials.access_token.trim().is_empty()
                    || credentials.refresh_token.trim().is_empty()
                    || credentials.expires_at == 0
                {
                    return Err(StorageError::Corrupt);
                }
                Ok(Some(credentials))
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(StorageError::Unavailable),
        }
    }

    /// Replace the record only after serialization and size validation succeed.
    pub fn write(&self, credentials: &Credentials) -> Result<(), StorageError> {
        let bytes = serde_json::to_vec(credentials).map_err(|_| StorageError::Corrupt)?;
        validate_secret_size(bytes.len(), cfg!(windows))?;
        self.entry
            .set_secret(&bytes)
            .map_err(|_| StorageError::Unavailable)
    }

    /// Remove the item; deleting an already absent item succeeds.
    pub fn delete(&self) -> Result<(), StorageError> {
        match self.entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(StorageError::Unavailable),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyring_core::api::CredentialStoreApi;
    use std::path::Path;

    fn root(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(name)
    }

    fn store(mock: &keyring_core::mock::Store, path: &Path) -> CredentialStore {
        let user = namespace(path).unwrap();
        let inner = mock.build(SERVICE, &user, None).unwrap();
        CredentialStore {
            entry: keyring::Entry { inner },
        }
    }

    fn record(token: &str) -> Credentials {
        Credentials {
            client_id: "client".into(),
            access_token: token.into(),
            refresh_token: "refresh".into(),
            expires_at: 123,
        }
    }

    #[test]
    fn refresh_only_expired_credentials_and_persist_rotation() {
        let mock = keyring_core::mock::Store::new().unwrap();
        let dir = root(&format!("connector-refresh-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let entry = store(&mock, &dir);
        assert!(
            refresh_checked(&dir, &entry, 123, |_| panic!())
                .unwrap()
                .is_none()
        );
        entry.write(&record("old")).unwrap();
        let current = refresh_checked(&dir, &entry, 122, |_| panic!())
            .unwrap()
            .unwrap();
        assert_eq!(current.access_token, "old");
        let renewed = refresh_checked(&dir, &entry, 123, |old| {
            assert_eq!(old.refresh_token, "refresh");
            Some(Credentials {
                expires_at: 423,
                refresh_token: "rotated".into(),
                ..record("new")
            })
        })
        .unwrap()
        .unwrap();
        assert_eq!(renewed.access_token, "new");
        let saved = refresh_checked(&dir, &entry, 124, |_| panic!())
            .unwrap()
            .unwrap();
        assert_eq!(saved.refresh_token, "rotated");
        assert_eq!(saved.expires_at, 423);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejected_refresh_preserves_storage_without_returning_expired_access() {
        let mock = keyring_core::mock::Store::new().unwrap();
        let dir = root(&format!("connector-denied-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let entry = store(&mock, &dir);
        entry.write(&record("old")).unwrap();
        assert!(matches!(
            refresh_checked(&dir, &entry, 124, |_| None),
            Err(StorageError::RefreshFailed)
        ));
        assert_eq!(entry.read().unwrap().unwrap().access_token, "old");
        entry.delete().unwrap();
        assert!(
            refresh_checked(&dir, &entry, 125, |_| panic!())
                .unwrap()
                .is_none()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn windows_credentials_do_not_roam() {
        assert_eq!(
            windows_modifiers().get("persistence").copied(),
            Some("Local")
        );
    }

    #[test]
    fn round_trip_delete_and_isolation() {
        let mock = keyring_core::mock::Store::new().unwrap();
        let a = store(&mock, &root("connector-a"));
        let again = store(&mock, &root("connector-a"));
        let b = store(&mock, &root("connector-b"));
        assert!(a.read().unwrap().is_none());
        a.write(&record("access")).unwrap();
        let saved = again.read().unwrap().unwrap();
        assert_eq!(saved.client_id, "client");
        assert_eq!(saved.access_token, "access");
        assert_eq!(saved.refresh_token, "refresh");
        assert_eq!(saved.expires_at, 123);
        assert!(b.read().unwrap().is_none());
        a.delete().unwrap();
        assert!(again.read().unwrap().is_none());
        a.delete().unwrap();
    }

    #[test]
    fn windows_secret_size_limit_is_exact_and_platform_specific() {
        assert_eq!(validate_secret_size(MAX_SECRET_BYTES, true), Ok(()));
        assert_eq!(
            validate_secret_size(MAX_SECRET_BYTES + 1, true),
            Err(StorageError::TooLarge)
        );
        assert_eq!(validate_secret_size(MAX_SECRET_BYTES + 1, false), Ok(()));
    }

    #[test]
    fn oversized_update_preserves_the_record_only_where_rejected() {
        let mock = keyring_core::mock::Store::new().unwrap();
        let a = store(&mock, &root("connector-limit"));
        let overhead = serde_json::to_vec(&record("")).unwrap().len();
        let fits = "x".repeat(MAX_SECRET_BYTES - overhead);
        a.write(&record(&fits)).unwrap();
        assert_eq!(a.read().unwrap().unwrap().access_token, fits);
        let over = format!("{}é", "x".repeat(MAX_SECRET_BYTES - overhead - 1));
        if cfg!(windows) {
            assert_eq!(a.write(&record(&over)), Err(StorageError::TooLarge));
            assert_eq!(a.read().unwrap().unwrap().access_token, fits);
        } else {
            a.write(&record(&over)).unwrap();
            assert_eq!(a.read().unwrap().unwrap().access_token, over);
        }
    }

    #[test]
    fn inaccessible_is_not_missing_and_failed_write_does_not_change_secret() {
        let mock = keyring_core::mock::Store::new().unwrap();
        let a = store(&mock, &root("connector-locked"));
        a.write(&record("kept")).unwrap();
        let cred = a
            .entry
            .inner
            .as_any()
            .downcast_ref::<keyring_core::mock::Cred>()
            .unwrap();
        let locked =
            || keyring_core::Error::NoStorageAccess(Box::new(std::io::Error::other("locked")));
        cred.set_error(locked());
        assert!(matches!(a.read(), Err(StorageError::Unavailable)));
        cred.set_error(locked());
        assert_eq!(a.write(&record("changed")), Err(StorageError::Unavailable));
        assert_eq!(a.read().unwrap().unwrap().access_token, "kept");
        cred.set_error(locked());
        assert_eq!(a.delete(), Err(StorageError::Unavailable));
        assert_eq!(a.read().unwrap().unwrap().access_token, "kept");
    }

    #[test]
    fn rejects_invalid_root_and_corrupt_record() {
        assert!(namespace(Path::new("relative")).is_err());
        let mock = keyring_core::mock::Store::new().unwrap();
        let a = store(&mock, &root("connector-corrupt"));
        a.entry.set_secret(b"not json").unwrap();
        assert!(matches!(a.read(), Err(StorageError::Corrupt)));
    }
}

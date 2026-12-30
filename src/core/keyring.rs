//! Stores keys and other secrets: in the keychain of the system, or in a
//! [`KeyFile`] if no keychain is running.

use super::key_file::{KeyFile, KeyFileError, SYSTEMD};
use std::error::Error;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

/// Opens a credential in the system keyring. All keyring access goes through
/// here, so that tests can never reach real credentials.
#[cfg(not(test))]
pub(crate) fn open_entry(service: &str, name: &str) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(service, name)
}

/// Opens an in-memory credential that starts out empty and is forgotten when
/// the entry is dropped.
#[cfg(test)]
pub(crate) fn open_entry(_service: &str, _name: &str) -> keyring::Result<keyring::Entry> {
    Ok(keyring::Entry::new_with_credential(Box::new(
        keyring::mock::MockCredential::default(),
    )))
}

/// The file that stands in for a keychain. Other systems always have one, and tests must
/// not reach the user's keys.
fn key_file() -> Option<&'static KeyFile> {
    static FILE: LazyLock<Option<KeyFile>> = LazyLock::new(|| {
        let dir = crate::core::config::data::Config::get_data_dir()?;
        Some(KeyFile::new(dir, SYSTEMD))
    });
    if cfg!(any(test, not(target_os = "linux"))) {
        return None;
    }
    FILE.as_ref()
}

/// Where a new key would be kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Storage {
    Keychain,
    KeyFile,
    /// This file will be created.
    NewEncryptedFile(PathBuf),
    /// Keys can only be kept in this file, in plain text, if the user agrees.
    NeedsConsent(PathBuf),
    /// This file can't be read, for this reason. A new one can take its place if the user
    /// agrees.
    Unreadable(PathBuf, String),
}

/// Finds out where keys can be kept. This can take a second.
pub fn storage() -> Storage {
    let is_running = !matches!(
        in_keychain("chabeau", "storage-check"),
        Err(KeyringAccessError::NotRunning(_))
    );
    match key_file() {
        Some(file) if !is_running => {
            if file.exists() {
                match file.check() {
                    Err(KeyFileError::Unreadable(path, error)) => Storage::Unreadable(path, error),
                    // Saving the key reports any other problem.
                    _ => Storage::KeyFile,
                }
            } else if file.can_encrypt() {
                Storage::NewEncryptedFile(file.encrypted_path())
            } else {
                Storage::NeedsConsent(file.plain_path())
            }
        }
        _ => Storage::Keychain,
    }
}

/// Why stored keys can't be used, if that has turned out already.
pub fn known_problem() -> Option<String> {
    key_file()?.known_problem()
}

/// Lets keys be kept in plain text, in a file that only the user can read.
pub fn allow_plain_key_file() -> Result<(), String> {
    key_file().map_or(Ok(()), |file| {
        file.allow_plain().map_err(|error| error.to_string())
    })
}

/// Starts a new file for keys, and keeps the unreadable one as a backup.
pub fn start_new_key_file() -> Result<(), String> {
    key_file().map_or(Ok(()), |file| {
        file.start_over().map_err(|error| error.to_string())
    })
}

/// Reads a credential, if there is one.
pub(crate) fn read(service: &str, name: &str) -> Result<Option<String>, KeyringAccessError> {
    match lookup(service, name) {
        Err(KeyringAccessError::NotRunning(_)) => Ok(None),
        found => found,
    }
}

/// Like [`read`], but fails if there is no place for credentials yet.
pub(crate) fn lookup(service: &str, name: &str) -> Result<Option<String>, KeyringAccessError> {
    let file = key_file().filter(|file| file.exists());
    match (in_keychain(service, name), file) {
        // The key may be from a time without a keychain.
        (Ok(None), Some(file)) => Ok(file.read(service, name).unwrap_or_default()),
        (Err(KeyringAccessError::NotRunning(_)), Some(file)) => Ok(file.read(service, name)?),
        (found, _) => found,
    }
}

fn in_keychain(service: &str, name: &str) -> Result<Option<String>, KeyringAccessError> {
    found(open_entry(service, name).and_then(|entry| entry.get_password()))
}

pub(crate) fn write(service: &str, name: &str, value: &str) -> Result<(), KeyringAccessError> {
    let written = open_entry(service, name).and_then(|entry| entry.set_password(value));
    match (written.map_err(KeyringAccessError::from), key_file()) {
        (Err(KeyringAccessError::NotRunning(_)), Some(file)) => {
            Ok(file.write(service, name, value)?)
        }
        (written, _) => written,
    }
}

/// Removes a credential and tells if there was one.
pub(crate) fn remove(service: &str, name: &str) -> Result<bool, KeyringAccessError> {
    let removed = found(open_entry(service, name).and_then(|entry| entry.delete_credential()));
    let removed = match removed {
        Err(KeyringAccessError::NotRunning(_)) => false,
        removed => removed?.is_some(),
    };
    match key_file() {
        Some(file) => Ok(file.remove(service, name)? || removed),
        None => Ok(removed),
    }
}

fn found<T>(result: keyring::Result<T>) -> Result<Option<T>, KeyringAccessError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Whether the error means that there is no keychain, rather than a locked one.
#[cfg(target_os = "linux")]
fn is_not_running(error: &keyring::Error) -> bool {
    let keyring::Error::PlatformFailure(error) = error else {
        return false;
    };
    let error = error
        .source()
        .and_then(|error| error.downcast_ref::<dbus::Error>());
    let name = error.and_then(|error| error.name()).unwrap_or_default();
    let name = name
        .strip_prefix("org.freedesktop.DBus.Error.")
        .unwrap_or(name);
    // The first four mean that there is no message bus.
    matches!(
        name,
        "NotSupported" | "FileNotFound" | "NoServer" | "BadAddress" | "ServiceUnknown"
    ) || name.starts_with("Spawn.")
}

#[cfg(not(target_os = "linux"))]
fn is_not_running(_: &keyring::Error) -> bool {
    false
}

/// Describes failures when attempting to access stored credentials.
#[derive(Debug)]
pub enum KeyringAccessError {
    /// There is no keychain, and no file that stands in for it.
    NotRunning(keyring::Error),
    File(KeyFileError),

    /// Temporary failure, such as a locked keychain. The operation may succeed later.
    Recoverable(keyring::Error),

    /// Permanent failure that cannot be resolved by retrying, such as invalid
    /// credentials or unsupported platform operations.
    Permanent(keyring::Error),
}

impl KeyringAccessError {
    /// Returns true when Chabeau can go on without stored credentials.
    pub fn is_recoverable(&self) -> bool {
        !matches!(self, KeyringAccessError::Permanent(_))
    }
}

impl From<keyring::Error> for KeyringAccessError {
    fn from(err: keyring::Error) -> Self {
        match err {
            err if is_not_running(&err) => KeyringAccessError::NotRunning(err),
            keyring::Error::PlatformFailure(_) | keyring::Error::NoStorageAccess(_) => {
                KeyringAccessError::Recoverable(err)
            }
            other => KeyringAccessError::Permanent(other),
        }
    }
}

impl From<KeyFileError> for KeyringAccessError {
    fn from(err: KeyFileError) -> Self {
        KeyringAccessError::File(err)
    }
}

impl fmt::Display for KeyringAccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning(_) => write!(f, "no keychain is running on this computer"),
            Self::File(err) => write!(f, "{err}"),
            Self::Recoverable(err @ keyring::Error::NoStorageAccess(_)) => {
                write!(f, "can't open the keychain, it may be locked ({err})")
            }
            Self::Recoverable(err) | Self::Permanent(err) => write!(f, "{err}"),
        }
    }
}

impl Error for KeyringAccessError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::File(_) => None,
            Self::NotRunning(err) | Self::Recoverable(err) | Self::Permanent(err) => Some(err),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SharedKeyringAccessError(Arc<KeyringAccessError>);

impl SharedKeyringAccessError {
    pub fn new(error: KeyringAccessError) -> Self {
        Self(Arc::new(error))
    }

    pub fn is_recoverable(&self) -> bool {
        self.0.is_recoverable()
    }
}

impl fmt::Display for SharedKeyringAccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&*self.0, f)
    }
}

impl Error for SharedKeyringAccessError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.0.source()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn error_named(name: &str) -> KeyringAccessError {
        let error = dbus::Error::new_custom(name, "message");
        let error = keyring::Error::PlatformFailure(Box::new(Wrapper(error)));
        KeyringAccessError::from(error)
    }

    /// Stands in for the error of the crate that talks to the keychain.
    #[derive(Debug)]
    struct Wrapper(dbus::Error);

    impl fmt::Display for Wrapper {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{}", self.0)
        }
    }

    impl Error for Wrapper {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(&self.0)
        }
    }

    #[test]
    fn a_missing_keychain_differs_from_one_that_does_not_answer() {
        for name in ["NotSupported", "ServiceUnknown", "Spawn.ExecFailed"] {
            let error = error_named(&format!("org.freedesktop.DBus.Error.{name}"));
            assert!(matches!(error, KeyringAccessError::NotRunning(_)), "{name}");
        }
        for name in ["NoReply", "AccessDenied"] {
            let error = error_named(&format!("org.freedesktop.DBus.Error.{name}"));
            assert!(
                matches!(error, KeyringAccessError::Recoverable(_)),
                "{name}"
            );
        }
    }
}

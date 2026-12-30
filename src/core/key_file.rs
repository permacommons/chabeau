//! Keeps keys in a file on computers without a keychain, such as most servers.
//!
//! The file is encrypted with `systemd-creds` where that works for users, which needs
//! systemd 256 or later. Only this user on this computer can decrypt it then. Elsewhere it's
//! plain text that only the user can read, and only if they agreed to that.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Values by service and name.
type Keys = BTreeMap<String, BTreeMap<String, String>>;

const ENCRYPTED: &str = "keys.cred";
const PLAIN: &str = "keys.json";
/// How long to go without trying to read a file again that couldn't be read.
const PATIENCE: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum KeyFileError {
    /// The file would be plain text, and the user hasn't agreed to that.
    NeedsConsent,
    /// This can be temporary, as decrypting depends on a service of the system.
    Unreadable(PathBuf, String),
    Io(PathBuf, io::Error),
}

impl std::fmt::Display for KeyFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeedsConsent => write!(f, "no keychain is running on this computer"),
            Self::Unreadable(path, error) => write!(
                f,
                "Can't read your keys in {} ({error}). This can be temporary, so Chabeau will try again. If it lasts, for example after a change to the firmware, enter a key again. Chabeau then offers to start a new file.",
                path.display()
            ),
            Self::Io(path, error) => write!(f, "{}: {error}", path.display()),
        }
    }
}

/// Encrypts and decrypts the file.
pub struct Cipher {
    pub encrypt: fn(&[u8]) -> io::Result<Vec<u8>>,
    pub decrypt: fn(&[u8]) -> io::Result<Vec<u8>>,
}

pub const SYSTEMD: Cipher = Cipher {
    encrypt: |keys| systemd_creds("encrypt", keys),
    decrypt: |file| systemd_creds("decrypt", file),
};

/// Passes keys only through pipes, as other users can see arguments.
fn systemd_creds(action: &str, input: &[u8]) -> io::Result<Vec<u8>> {
    let mut child = Command::new("systemd-creds")
        .args([action, "--user", "--name=chabeau-keys", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // It reads everything before it writes. If it doesn't, its message says more.
    let written = child.stdin.take().map(|mut stdin| stdin.write_all(input));
    let output = child.wait_with_output()?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(message.trim().to_owned()));
    }
    written.transpose()?;
    Ok(output.stdout)
}

/// Tells whether a file has changed.
type Stamp = (PathBuf, SystemTime, u64);

struct Cached {
    stamp: Stamp,
    keys: Result<Keys, String>,
    read_at: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AfterFailure {
    /// Give the same answer for a while.
    Wait,
    TryAgain,
}

pub struct KeyFile {
    dir: PathBuf,
    cipher: Cipher,
    /// Decrypting can take seconds, even if it fails.
    cache: Mutex<Option<Cached>>,
    patience: Duration,
}

impl KeyFile {
    pub fn new(dir: PathBuf, cipher: Cipher) -> Self {
        Self {
            dir,
            cipher,
            cache: Mutex::default(),
            patience: PATIENCE,
        }
    }

    pub fn encrypted_path(&self) -> PathBuf {
        self.dir.join(ENCRYPTED)
    }

    pub fn plain_path(&self) -> PathBuf {
        self.dir.join(PLAIN)
    }

    /// The file in use, if there is one.
    fn path(&self) -> Option<PathBuf> {
        [self.encrypted_path(), self.plain_path()]
            .into_iter()
            .find(|path| path.exists())
    }

    pub fn exists(&self) -> bool {
        self.path().is_some()
    }

    /// Why the keys in the file can't be used, if that has turned out already.
    pub fn known_problem(&self) -> Option<String> {
        let cache = self.cache.lock().unwrap_or_else(|cache| cache.into_inner());
        let cached = cache.as_ref()?;
        let error = cached.keys.as_ref().err()?;
        let path = cached.stamp.0.clone();
        Some(KeyFileError::Unreadable(path, error.clone()).to_string())
    }

    /// Finds out whether the keys can be read now, even if they couldn't before.
    pub fn check(&self) -> Result<(), KeyFileError> {
        self.load(AfterFailure::TryAgain).map(drop)
    }

    pub fn can_encrypt(&self) -> bool {
        (self.cipher.encrypt)(b"{}").is_ok()
    }

    /// Creates a file for keys in plain text. The file stands for the user's consent.
    pub fn allow_plain(&self) -> Result<(), KeyFileError> {
        if self.exists() {
            return Ok(());
        }
        replace(&self.plain_path(), b"{}")
    }

    pub fn read(&self, service: &str, name: &str) -> Result<Option<String>, KeyFileError> {
        let keys = self.load(AfterFailure::Wait)?;
        Ok(keys.get(service).and_then(|keys| keys.get(name)).cloned())
    }

    pub fn write(&self, service: &str, name: &str, value: &str) -> Result<(), KeyFileError> {
        let _lock = self.lock()?;
        let mut keys = self.load(AfterFailure::TryAgain)?;
        let service = keys.entry(service.to_owned()).or_default();
        service.insert(name.to_owned(), value.to_owned());
        self.save(keys)
    }

    /// Removes a key and tells if there was one.
    pub fn remove(&self, service: &str, name: &str) -> Result<bool, KeyFileError> {
        if !self.exists() {
            return Ok(false);
        }
        let _lock = self.lock()?;
        let mut keys = self.load(AfterFailure::TryAgain)?;
        let removed = keys.get_mut(service).and_then(|keys| keys.remove(name));
        if removed.is_none() {
            return Ok(false);
        }
        self.save(keys)?;
        Ok(true)
    }

    /// Replaces a file that can't be read with an empty one of the same kind, and keeps the
    /// old one as a backup. Only for users who agreed, as their keys may still be readable
    /// later.
    pub fn start_over(&self) -> Result<(), KeyFileError> {
        let _lock = self.lock()?;
        let path = match self.load(AfterFailure::TryAgain) {
            Err(KeyFileError::Unreadable(path, _)) => path,
            loaded => return loaded.map(drop),
        };
        let failed = |error| KeyFileError::Io(path.clone(), error);
        let mut empty = b"{}".to_vec();
        if path == self.encrypted_path() {
            empty = (self.cipher.encrypt)(&empty).map_err(failed)?;
            // If this fails too, the reason isn't the file, and a new one wouldn't help.
            (self.cipher.decrypt)(&empty).map_err(failed)?;
        }
        fs::rename(&path, unused_backup(&path)).map_err(failed)?;
        replace(&path, &empty)
    }

    /// Keeps other Chabeaus from changing the file until the result is dropped.
    fn lock(&self) -> Result<File, KeyFileError> {
        let path = self.dir.join("keys.lock");
        let lock = || {
            fs::create_dir_all(&self.dir)?;
            let file = File::create(&path)?;
            file.lock()?;
            Ok(file)
        };
        lock().map_err(|error| KeyFileError::Io(path.clone(), error))
    }

    fn load(&self, after_failure: AfterFailure) -> Result<Keys, KeyFileError> {
        let Some(path) = self.path() else {
            return Ok(Keys::new());
        };
        // Held while decrypting, so that others wait for the result.
        let mut cache = self.cache.lock().unwrap_or_else(|cache| cache.into_inner());
        let failed = |error| KeyFileError::Io(path.clone(), error);
        let stamp = stamp(&path).map_err(failed)?;
        let is_current = |cached: &&Cached| {
            let waits = after_failure == AfterFailure::Wait;
            cached.stamp == stamp
                && (cached.keys.is_ok() || (waits && cached.read_at.elapsed() < self.patience))
        };
        if let Some(cached) = cache.as_ref().filter(is_current) {
            let keys = cached.keys.clone();
            return keys.map_err(|error| KeyFileError::Unreadable(path, error));
        }
        let contents = fs::read(&path).map_err(failed)?;
        let contents = match path == self.encrypted_path() {
            true => (self.cipher.decrypt)(&contents),
            false => Ok(contents),
        };
        let keys = contents.and_then(|contents| Ok(serde_json::from_slice(&contents)?));
        let keys: Result<Keys, String> = keys.map_err(|error| error.to_string());
        *cache = Some(Cached {
            stamp,
            keys: keys.clone(),
            read_at: Instant::now(),
        });
        keys.map_err(|error| KeyFileError::Unreadable(path, error))
    }

    /// Encrypts the file as soon as that's possible, and never goes back to plain text.
    fn save(&self, keys: Keys) -> Result<(), KeyFileError> {
        let (encrypted, plain) = (self.encrypted_path(), self.plain_path());
        let contents = serde_json::to_vec(&keys)
            .map_err(|error| KeyFileError::Io(plain.clone(), error.into()))?;
        let path = match (self.cipher.encrypt)(&contents) {
            Ok(contents) => {
                replace(&encrypted, &contents)?;
                if plain.exists() {
                    fs::remove_file(&plain).map_err(|error| KeyFileError::Io(plain, error))?;
                }
                encrypted
            }
            Err(error) if encrypted.exists() => return Err(KeyFileError::Io(encrypted, error)),
            Err(_) if plain.exists() => {
                replace(&plain, &contents)?;
                plain
            }
            Err(_) => return Err(KeyFileError::NeedsConsent),
        };
        let mut cache = self.cache.lock().unwrap_or_else(|cache| cache.into_inner());
        *cache = stamp(&path).ok().map(|stamp| Cached {
            stamp,
            keys: Ok(keys),
            read_at: Instant::now(),
        });
        Ok(())
    }
}

/// A name for a backup that doesn't replace an earlier one.
fn unused_backup(path: &Path) -> PathBuf {
    let backup = |number: u32| {
        let mut name = path.as_os_str().to_owned();
        name.push(match number {
            1 => ".old".to_owned(),
            _ => format!(".old-{number}"),
        });
        PathBuf::from(name)
    };
    let mut names = (1..).map(backup);
    names.find(|name| !name.exists()).expect("endless names")
}

fn stamp(path: &Path) -> io::Result<Stamp> {
    let metadata = fs::metadata(path)?;
    Ok((path.to_owned(), metadata.modified()?, metadata.len()))
}

/// Writes a file that only the user can read, in one step.
fn replace(path: &Path, contents: &[u8]) -> Result<(), KeyFileError> {
    let write = || {
        let dir = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(contents)?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        Ok(())
    };
    write().map_err(|error| KeyFileError::Io(path.to_owned(), error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn reversed(text: &[u8]) -> io::Result<Vec<u8>> {
        Ok(text.iter().rev().copied().collect())
    }

    fn unsupported(_: &[u8]) -> io::Result<Vec<u8>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    const WORKING: Cipher = Cipher {
        encrypt: reversed,
        decrypt: reversed,
    };
    const MISSING: Cipher = Cipher {
        encrypt: unsupported,
        decrypt: unsupported,
    };

    fn file(dir: &tempfile::TempDir, cipher: Cipher) -> KeyFile {
        KeyFile::new(dir.path().join("data"), cipher)
    }

    #[test]
    fn keys_are_encrypted_without_asking_if_possible() {
        let dir = tempfile::tempdir().unwrap();
        let keys = file(&dir, WORKING);
        assert!(!keys.exists());
        assert_eq!(keys.read("a", "x").unwrap(), None);
        assert!(!keys.remove("a", "x").unwrap());

        keys.write("a", "x", "secret").unwrap();
        keys.write("b", "x", "other").unwrap();
        let contents = fs::read_to_string(keys.encrypted_path()).unwrap();
        assert!(!contents.contains("secret") && contents.contains("terces"));
        assert!(!keys.plain_path().exists());

        let reopened = file(&dir, WORKING);
        assert_eq!(reopened.read("a", "x").unwrap().unwrap(), "secret");
        assert!(reopened.remove("a", "x").unwrap());
        assert_eq!(keys.read("a", "x").unwrap(), None);
        assert_eq!(keys.read("b", "x").unwrap().unwrap(), "other");
    }

    #[test]
    fn plain_text_needs_consent_and_is_encrypted_later() {
        let dir = tempfile::tempdir().unwrap();
        let keys = file(&dir, MISSING);
        let refused = keys.write("a", "x", "secret");
        assert!(matches!(refused, Err(KeyFileError::NeedsConsent)));
        assert!(!keys.exists());

        keys.allow_plain().unwrap();
        keys.write("a", "x", "secret").unwrap();
        assert_eq!(keys.read("a", "x").unwrap().unwrap(), "secret");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(keys.plain_path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let upgraded = file(&dir, WORKING);
        upgraded.write("a", "y", "new").unwrap();
        assert!(!upgraded.plain_path().exists());
        assert_eq!(upgraded.read("a", "x").unwrap().unwrap(), "secret");
    }

    #[test]
    fn an_encrypted_file_never_becomes_plain_text() {
        let dir = tempfile::tempdir().unwrap();
        file(&dir, WORKING).write("a", "x", "secret").unwrap();
        let broken = file(
            &dir,
            Cipher {
                encrypt: unsupported,
                decrypt: reversed,
            },
        );
        assert!(broken.write("a", "y", "new").is_err());
        assert!(!broken.plain_path().exists());
        assert_eq!(broken.read("a", "x").unwrap().unwrap(), "secret");
    }

    thread_local! {
        static IS_DOWN: Cell<bool> = const { Cell::new(false) };
    }

    /// Can read files again after a while, like the service of the system.
    const FLAKY: Cipher = Cipher {
        encrypt: reversed,
        decrypt: |text| match IS_DOWN.get() {
            true => Err(io::ErrorKind::TimedOut.into()),
            false => reversed(text),
        },
    };

    fn names(dir: &tempfile::TempDir) -> Vec<String> {
        let files = fs::read_dir(dir.path().join("data")).unwrap();
        let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.filter(|name| name != "keys.lock").collect();
        names.sort();
        names
    }

    #[test]
    fn keys_survive_a_temporary_failure() {
        let dir = tempfile::tempdir().unwrap();
        file(&dir, WORKING).write("a", "x", "secret").unwrap();
        let mut keys = file(&dir, FLAKY);
        IS_DOWN.set(true);
        let failed = keys.read("a", "x");
        assert!(matches!(failed, Err(KeyFileError::Unreadable(..))));
        assert!(keys.known_problem().unwrap().contains("keys.cred"));

        IS_DOWN.set(false);
        assert!(
            keys.read("a", "x").is_err(),
            "each attempt can take seconds"
        );
        keys.patience = Duration::ZERO;
        assert_eq!(keys.read("a", "x").unwrap().unwrap(), "secret");

        IS_DOWN.set(true);
        let keys = file(&dir, FLAKY);
        assert!(keys.read("a", "x").is_err());
        IS_DOWN.set(false);
        keys.write("a", "y", "new").unwrap();
        assert_eq!(keys.read("a", "x").unwrap().unwrap(), "secret");
        assert_eq!(keys.read("a", "y").unwrap().unwrap(), "new");
        assert_eq!(keys.known_problem(), None);
        assert_eq!(names(&dir), ["keys.cred"]);
    }

    #[test]
    fn an_unreadable_file_is_only_replaced_on_request() {
        let dir = tempfile::tempdir().unwrap();
        let keys = file(&dir, WORKING);
        let mut backups = Vec::new();
        for (backup, contents) in [("keys.cred.old", "first"), ("keys.cred.old-2", "second")] {
            keys.write("a", "x", "secret").unwrap();
            keys.start_over().unwrap();
            assert!(keys.read("a", "x").unwrap().is_some(), "it can be read");

            fs::write(keys.encrypted_path(), contents).unwrap();
            let refused = keys.write("a", "y", "new");
            assert!(matches!(refused, Err(KeyFileError::Unreadable(..))));
            assert!(keys.remove("a", "x").is_err());
            assert_eq!(fs::read_to_string(keys.encrypted_path()).unwrap(), contents);

            keys.start_over().unwrap();
            assert_eq!(keys.read("a", "x").unwrap(), None);
            backups.push((backup, contents));
            for (backup, contents) in &backups {
                let backup = dir.path().join("data").join(backup);
                assert_eq!(fs::read_to_string(backup).unwrap(), *contents);
            }
        }
    }

    #[test]
    fn an_unreadable_file_stays_if_a_new_one_would_not_help() {
        let dir = tempfile::tempdir().unwrap();
        file(&dir, WORKING).write("a", "x", "secret").unwrap();
        IS_DOWN.set(true);
        for cipher in [FLAKY, MISSING] {
            assert!(file(&dir, cipher).start_over().is_err());
            assert_eq!(names(&dir), ["keys.cred"]);
        }
        IS_DOWN.set(false);
        let keys = file(&dir, FLAKY);
        assert_eq!(keys.read("a", "x").unwrap().unwrap(), "secret");
    }

    #[test]
    fn a_damaged_plain_file_can_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let keys = file(&dir, MISSING);
        keys.allow_plain().unwrap();
        fs::write(keys.plain_path(), "{\"a\":").unwrap();
        assert!(keys.write("a", "x", "secret").is_err());
        keys.start_over().unwrap();
        keys.write("a", "x", "secret").unwrap();
        assert_eq!(keys.read("a", "x").unwrap().unwrap(), "secret");
        assert_eq!(names(&dir), ["keys.json", "keys.json.old"]);
    }
}

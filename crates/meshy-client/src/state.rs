//! The files of a device: its key, the hub it belongs to, and the hub's last answer.

use std::fs;
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use meshy_core::hub::{Current, Membership};
use meshy_core::keys::SecretKey;
use serde::de::DeserializeOwned;
use serde::Serialize;
use tracing::{debug, warn};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct FileError(String);

impl FileError {
    pub fn new(path: &Path, problem: impl std::fmt::Display) -> Self {
        Self(format!("{}: {problem}", path.display()))
    }
}

/// A folder that only this device's owner can read
#[derive(Debug, Clone)]
pub struct State(PathBuf);

impl State {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self(folder.into())
    }

    fn key_file(&self) -> PathBuf {
        self.0.join("key")
    }

    fn membership_file(&self) -> PathBuf {
        self.0.join("hub.json")
    }

    fn network_file(&self) -> PathBuf {
        self.0.join("network.json")
    }

    /// Returns the existing key if there is one, because the hub knows this device by it
    pub fn key(&self) -> Result<SecretKey, FileError> {
        let path = &self.key_file();
        let error = |e: io::Error| FileError::new(path, e);
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                debug!("creating a key");
                let key = SecretKey::generate().map_err(|e| FileError::new(path, e))?;
                write(path, format!("{}\n", *key.reveal()).as_bytes()).map_err(error)?;
                return Ok(key);
            }
            Err(e) => return Err(error(e)),
        };
        let mode = fs::metadata(path).map_or(0, |m| m.permissions().mode());
        if mode & 0o077 != 0 {
            warn!(path = %path.display(), mode = format!("{:o}", mode & 0o777), "other users can read the private key");
        }
        text.trim().parse().map_err(|e| FileError::new(path, e))
    }

    /// Nothing if this device didn't join a network
    pub fn membership(&self) -> Result<Option<Membership>, FileError> {
        read(&self.membership_file())
    }

    pub fn save_membership(&self, membership: &Membership) -> Result<(), FileError> {
        save(&self.membership_file(), membership)
    }

    /// The hub's last answer. It only helps until the next one, so a file that can't be
    /// used is no reason to give up.
    pub fn network(&self) -> Option<Current> {
        read(&self.network_file()).unwrap_or_else(|e| {
            warn!("can't use the network from last time: {e}");
            None
        })
    }

    pub fn save_network(&self, network: &Current) {
        if let Err(e) = save(&self.network_file(), network) {
            warn!("can't keep the network for the next start: {e}");
        }
    }

    /// Removes everything, also the key: with a new one, nobody can tell that it was the
    /// same device.
    pub fn clear(&self) -> Result<(), FileError> {
        // The membership first. Without it, the others don't matter.
        for path in [self.membership_file(), self.network_file(), self.key_file()] {
            match fs::remove_file(&path) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(FileError::new(&path, e)),
                _ => {}
            }
        }
        Ok(())
    }
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, FileError> {
    match fs::read(path) {
        Ok(content) => serde_json::from_slice(&content)
            .map(Some)
            .map_err(|e| FileError::new(path, e)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(FileError::new(path, e)),
    }
}

fn save(path: &Path, value: &impl Serialize) -> Result<(), FileError> {
    let content = serde_json::to_vec_pretty(value).map_err(|e| FileError::new(path, e))?;
    write(path, &content).map_err(|e| FileError::new(path, e))
}

/// Replaces the file as a whole, so a crash or a full disk can't leave half of it
fn write(path: &Path, content: &[u8]) -> io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700).create(folder)?;
    let new = path.with_extension("new");
    // Left over from a crash. It would keep its permissions if it was opened again.
    match fs::remove_file(&new) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut options = fs::OpenOptions::new();
    let options = options.write(true).create_new(true).mode(0o600);
    let mut file = options.open(&new)?;
    file.write_all(content)?;
    file.sync_all()?;
    fs::rename(&new, path)?;
    // The new name has to survive a power cut as well
    fs::File::open(folder)?.sync_all()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A folder that is removed at the end of the test
    pub struct Folder(pub PathBuf);
    impl Folder {
        pub fn new(name: &str) -> Self {
            let name = format!("meshy-client-{}-{name}", std::process::id());
            Self(std::env::temp_dir().join(name))
        }
        pub fn state(&self) -> State {
            State::new(self.0.join("state"))
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub fn membership(url: &str) -> Membership {
        Membership {
            url: url.into(),
            // Any valid one
            hub: "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE="
                .parse()
                .unwrap(),
        }
    }

    #[test]
    fn a_key_is_created_once_and_only_readable_by_its_owner() {
        let folder = Folder::new("key");
        let state = folder.state();
        let key = state.key().unwrap();
        assert_eq!(state.key().unwrap(), key);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&state.key_file()), 0o600);
        assert_eq!(mode(&state.0), 0o700);

        fs::write(state.key_file(), "hello").unwrap();
        assert!(state.key().is_err(), "a broken one isn't replaced");
        assert_eq!(fs::read_to_string(state.key_file()).unwrap(), "hello");
    }

    #[test]
    fn leaving_removes_everything() {
        let folder = Folder::new("clear");
        let state = folder.state();
        assert_eq!(state.membership().unwrap(), None);
        let membership = membership("https://hub");
        state.save_membership(&membership).unwrap();
        let key = state.key().unwrap();
        assert_eq!(state.membership().unwrap(), Some(membership));
        state.clear().unwrap();
        state.clear().unwrap();
        assert_eq!(state.membership().unwrap(), None);
        assert_ne!(state.key().unwrap(), key);
    }

    #[test]
    fn only_a_broken_membership_is_an_error() {
        let folder = Folder::new("broken");
        let state = folder.state();
        state.key().unwrap();
        fs::write(state.network_file(), "{").unwrap();
        fs::write(state.membership_file(), "{").unwrap();
        assert_eq!(state.network(), None);
        let error = state.membership().unwrap_err().to_string();
        assert!(error.contains("hub.json: "), "{error}");
    }
}

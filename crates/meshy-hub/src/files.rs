//! Files of the hub: its settings, its key, and how it writes.

use std::fs;
use std::io::{ErrorKind, Write};
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use meshy_core::config::Relay;
use meshy_core::keys::SecretKey;
use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct FileError(String);

impl FileError {
    pub fn new(path: &Path, problem: impl std::fmt::Display) -> Self {
        Self(format!("{}: {problem}", path.display()))
    }
}

/// What can be set in `hub.toml`
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// Where devices reach the hub. Becomes part of every invite.
    pub url: String,
    /// The API for devices. nginx passes requests on to it.
    #[serde(default = "listen")]
    pub listen: SocketAddr,
    /// Where `derper` asks who may use the relay. Must not be reachable from outside.
    #[serde(default = "relay_listen")]
    pub relay_listen: SocketAddr,
    /// How long an invite can be used
    #[serde(default = "invite_hours")]
    pub invite_hours: u32,
    /// For tests. Without TLS, anyone on the way can read invites and tokens.
    #[serde(default)]
    pub allow_http: bool,
    /// Like `RUST_LOG`
    #[serde(default = "log")]
    pub log: String,
    #[serde(default, rename = "relay")]
    pub relays: Vec<Relay>,
}

fn listen() -> SocketAddr {
    ([127, 0, 0, 1], 8080).into()
}

fn relay_listen() -> SocketAddr {
    ([127, 0, 0, 1], 8081).into()
}

fn invite_hours() -> u32 {
    24
}

fn log() -> String {
    "info".into()
}

impl Settings {
    pub fn read(path: &Path) -> Result<Self, FileError> {
        let text = fs::read_to_string(path).map_err(|e| FileError::new(path, e))?;
        let mut settings: Self = toml::from_str(&text).map_err(|e| FileError::new(path, e))?;
        settings.check().map_err(|e| FileError::new(path, e))?;
        // Paths are added to it, and it has to be the same in every invite
        settings
            .url
            .truncate(settings.url.trim_end_matches('/').len());
        Ok(settings)
    }

    fn check(&self) -> Result<(), &'static str> {
        if !self.url.starts_with("https://") {
            if !self.url.starts_with("http://") {
                return Err("url: it has to start with https://");
            }
            if !self.allow_http {
                return Err(
                    "url: without https, others can read invites. Only tests should set allow_http",
                );
            }
        }
        if self.invite_hours == 0 {
            return Err("invite_hours: invites would be over at once");
        }
        if self.relays.is_empty() {
            return Err("there is no relay, add a [[relay]]");
        }
        if self.relays.iter().any(|r| r.host.is_empty() || r.port == 0) {
            return Err("a relay needs a host and a port");
        }
        Ok(())
    }
}

/// Replaces the file as a whole, so a crash leaves the old or the new one. Only the owner
/// can read it.
pub fn write(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    let folder = folder.unwrap_or(Path::new("."));
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700).create(folder)?;

    let new = path.with_extension("new");
    // Left over from a crash. It would keep its permissions if it was opened again.
    match fs::remove_file(&new) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut options = fs::OpenOptions::new();
    let mut file = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&new)?;
    file.write_all(content)?;
    file.sync_all()?;
    fs::rename(&new, path)?;
    // The new name has to survive a power cut as well
    fs::File::open(folder)?.sync_all()
}

/// The hub's key, or `None` if it has none yet
pub fn read_key(path: &Path) -> Result<Option<SecretKey>, FileError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text.parse().map_err(|e| FileError::new(path, e))?)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(FileError::new(path, e)),
    }
}

pub fn create_key(path: &Path) -> Result<SecretKey, FileError> {
    let key = SecretKey::generate().map_err(|e| FileError::new(path, e))?;
    let text = key.reveal();
    write(path, text.as_bytes()).map_err(|e| FileError::new(path, e))?;
    Ok(key)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A folder that is removed at the end of the test
    pub struct Folder(pub PathBuf);
    impl Folder {
        pub fn new() -> Self {
            static NUMBER: AtomicU32 = AtomicU32::new(0);
            let number = NUMBER.fetch_add(1, Ordering::Relaxed);
            let name = format!("meshy-hub-{}-{number}", std::process::id());
            let path = std::env::temp_dir().join(name);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const RELAY: &str = "[[relay]]\nhost = \"r\"\nip = \"192.0.2.1\"\nport = 443\ntls = true\n";

    fn read(text: &str) -> Result<Settings, FileError> {
        let folder = Folder::new();
        let file = folder.0.join("hub.toml");
        fs::write(&file, text).unwrap();
        Settings::read(&file)
    }

    #[test]
    fn only_the_url_and_a_relay_are_needed() {
        let settings = read(&format!("url = \"https://mesh.example.com/\"\n{RELAY}")).unwrap();
        assert_eq!(settings.url, "https://mesh.example.com");
        assert!(settings.listen.ip().is_loopback());
        assert!(settings.relay_listen.ip().is_loopback());
        assert_eq!(settings.relays.len(), 1);
    }

    #[test]
    fn bad_settings_are_refused() {
        let http = "url = \"http://mesh.example.com\"\n";
        for bad in [
            RELAY.to_owned(),
            "url = \"https://a\"\n".to_owned(),
            format!("url = \"mesh.example.com\"\n{RELAY}"),
            format!("{http}{RELAY}"),
            format!("url = \"https://a\"\ninvite_hours = 0\n{RELAY}"),
            format!("url = \"https://a\"\ncolour = 1\n{RELAY}"),
            format!("url = \"https://a\"\n{}", RELAY.replace("443", "0")),
        ] {
            assert!(read(&bad).is_err(), "{bad}");
        }
        assert!(read(&format!("{http}allow_http = true\n{RELAY}")).is_ok());
    }

    #[test]
    fn files_are_private_and_replaced_as_a_whole() {
        let folder = Folder::new();
        let file = folder.0.join("state/file");
        for content in ["first", "second"] {
            // A crash left this, readable by everyone
            let _ = fs::write(file.with_extension("new"), "half");
            write(&file, content.as_bytes()).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), content);
            let mode = fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn the_key_stays_the_same() {
        let folder = Folder::new();
        let file = folder.0.join("key");
        assert!(read_key(&file).unwrap().is_none());
        let key = create_key(&file).unwrap();
        assert_eq!(read_key(&file).unwrap(), Some(key));
        fs::write(&file, "hello").unwrap();
        assert!(read_key(&file).is_err());
    }
}

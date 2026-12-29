//! Files of the hub: its settings, its key, and how it writes.

use std::fs;
use std::io::{ErrorKind, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use axum::http::Uri;
use meshy_core::config::{Relay, STUN_PORT};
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
    /// Of this server. Devices use it to reach the relay when name lookups don't work.
    pub public_ip: Ipv4Addr,
    /// The API for devices. nginx passes requests on to it.
    #[serde(default = "listen")]
    pub listen: SocketAddr,
    /// The web page. Off without it. Whoever reaches it can let devices in, so only nginx
    /// should, after asking for a password.
    pub web_listen: Option<SocketAddr>,
    /// Public UDP ports, for telling devices their addresses. Needs the right to create
    /// WireGuard interfaces, see `stun.rs`. Off without it.
    pub stun_ports: Option<[u16; 2]>,
    /// How long an invite can be used
    #[serde(default = "invite_hours")]
    pub invite_hours: u32,
    /// For tests. Without TLS, anyone on the way can read invites and tokens.
    #[serde(default)]
    pub allow_http: bool,
    /// Like `RUST_LOG`
    #[serde(default = "log")]
    pub log: String,
}

fn listen() -> SocketAddr {
    ([127, 0, 0, 1], 8080).into()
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
        let url: Uri = self.url.parse().map_err(|_| "url: this isn't a URL")?;
        match url.scheme_str() {
            Some("https") => {}
            Some("http") if self.allow_http => {}
            _ => return Err("url: it has to start with https://, or others can read invites"),
        }
        // The relay is always at /derp
        if url.path() != "/" || url.query().is_some() || self.url.contains(['@', '#']) {
            return Err("url: only a host and a port are possible");
        }
        if let Some([first, second]) = self.stun_ports {
            if first == second || [first, second].iter().any(|p| [0, STUN_PORT].contains(p)) {
                return Err("stun_ports: two different ports are needed, but not 0 or 3478");
            }
        }
        if self.invite_hours == 0 {
            return Err("invite_hours: invites would be over at once");
        }
        Ok(())
    }

    /// Where members find the relay. It's part of the hub, so that follows from the URL.
    pub fn relay(&self) -> Relay {
        let url: Uri = self.url.parse().unwrap_or_default();
        let tls = url.scheme_str() == Some("https");
        Relay {
            host: url.host().unwrap_or_default().to_owned(),
            ip: self.public_ip,
            port: url.port_u16().unwrap_or(if tls { 443 } else { 80 }),
            tls,
            // Has a key, which isn't a setting
            stun: None,
        }
    }
}

/// The folder of a file, which is created if it's missing
fn folder_of(path: &Path) -> std::io::Result<&Path> {
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    let folder = folder.unwrap_or(Path::new("."));
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700).create(folder)?;
    Ok(folder)
}

/// Creates an empty file that only the owner can read, unless there is one already
pub fn create_private(path: &Path) -> std::io::Result<()> {
    folder_of(path)?;
    let mut options = fs::OpenOptions::new();
    let options = options.write(true).create(true).truncate(false);
    options.mode(0o600).open(path).map(drop)
}

/// Replaces the file as a whole, so a crash leaves the old or the new one. Only the owner
/// can read it.
pub fn write(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let folder = folder_of(path)?;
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

    const IP: &str = "public_ip = \"192.0.2.1\"\n";

    fn read(text: &str) -> Result<Settings, FileError> {
        let folder = Folder::new();
        let file = folder.0.join("hub.toml");
        fs::write(&file, text).unwrap();
        Settings::read(&file)
    }

    #[test]
    fn only_the_url_and_the_address_are_needed() {
        let settings = read(&format!("url = \"https://mesh.example.com/\"\n{IP}")).unwrap();
        assert_eq!(settings.url, "https://mesh.example.com");
        assert!(settings.listen.ip().is_loopback());
    }

    #[test]
    fn the_relay_is_where_the_url_points() {
        for (url, host, port, tls) in [
            ("https://mesh.example.com", "mesh.example.com", 443, true),
            (
                "https://mesh.example.com:8443",
                "mesh.example.com",
                8443,
                true,
            ),
            ("http://10.0.0.1", "10.0.0.1", 80, false),
        ] {
            let text = format!("url = \"{url}\"\nallow_http = true\n{IP}");
            let relay = read(&text).unwrap().relay();
            assert_eq!((relay.host.as_str(), relay.port), (host, port));
            assert_eq!((relay.ip, relay.tls), ([192, 0, 2, 1].into(), tls));
        }
    }

    #[test]
    fn bad_settings_are_refused() {
        for url in [
            "",
            "https://",
            "mesh.example.com",
            "http://mesh.example.com",
            "https://mesh.example.com/hub",
            "https://mesh.example.com?a",
            "https://user@mesh.example.com",
        ] {
            assert!(read(&format!("url = \"{url}\"\n{IP}")).is_err(), "{url}");
        }
        let url = "url = \"https://a\"\n";
        for bad in [
            IP.to_owned(),
            url.to_owned(),
            format!("{url}{IP}invite_hours = 0\n"),
            format!("{url}{IP}colour = 1\n"),
            format!("{url}{IP}stun_ports = [3479, 3479]\n"),
            format!("{url}{IP}stun_ports = [3478, 3479]\n"),
            format!("{url}{IP}stun_ports = [3479]\n"),
        ] {
            assert!(read(&bad).is_err(), "{bad}");
        }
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

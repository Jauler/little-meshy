//! The files `meshyd` and `meshy` work with.

use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use meshy_core::config::Network;
use meshy_core::keys::SecretKey;
use serde::Deserialize;
use tracing::{debug, warn};

const DEFAULT_CONFIG: &str = "/etc/meshy/meshyd.toml";
/// Of a tun interface or any other, without the final zero byte
const MAX_INTERFACE_NAME: usize = 15;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct FileError(String);

impl FileError {
    fn new(path: &Path, problem: impl std::fmt::Display) -> Self {
        Self(format!("{}: {problem}", path.display()))
    }
}

/// Where the network file and the key are
#[derive(Debug, Clone, clap::Args)]
pub struct NodeFiles {
    /// All nodes and relays, the same file on every machine
    #[arg(long, value_name = "FILE", default_value = "/etc/meshy/network.toml")]
    pub network: PathBuf,
    /// This machine's private key
    #[arg(long, value_name = "FILE", default_value = "/var/lib/meshy/key")]
    pub key: PathBuf,
}

#[derive(Debug, Clone, clap::Args)]
pub struct SocketPath {
    /// Where the daemon can be reached
    #[arg(long, value_name = "FILE", default_value = "/run/meshy.sock")]
    pub socket: PathBuf,
}

impl NodeFiles {
    pub fn read_network(&self) -> Result<Network, FileError> {
        let path = &self.network;
        let text = fs::read_to_string(path).map_err(|e| FileError::new(path, e))?;
        // Every problem names its line, so give each one the file as well
        Network::parse(&text).map_err(|problems| {
            let lines = problems.0.iter().map(|p| FileError::new(path, p).0);
            FileError(lines.collect::<Vec<_>>().join("\n"))
        })
    }

    pub fn read_key(&self) -> Result<SecretKey, FileError> {
        let path = &self.key;
        let text = fs::read_to_string(path).map_err(|e| match e.kind() {
            ErrorKind::NotFound => FileError::new(path, "no key yet, create one with meshy init"),
            _ => FileError::new(path, e),
        })?;
        let mode = fs::metadata(path).map_or(0, |m| m.permissions().mode());
        if mode & 0o077 != 0 {
            warn!(path = %path.display(), mode = format!("{:o}", mode & 0o777), "other users can read the private key");
        }
        text.parse().map_err(|e| FileError::new(path, e))
    }

    /// Returns the existing key if there is one, because replacing it would cut this
    /// machine off from the others. The flag says whether it's new.
    pub fn read_or_create_key(&self) -> Result<(SecretKey, bool), FileError> {
        let path = &self.key;
        if path.exists() {
            return Ok((self.read_key()?, false));
        }
        let error = |e: std::io::Error| FileError::new(path, e);
        let key = SecretKey::generate().map_err(|e| FileError::new(path, e))?;
        if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder.create(folder).map_err(error)?;
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        let mut file = options.open(path).map_err(error)?;
        file.write_all(key.reveal().as_bytes()).map_err(error)?;
        file.write_all(b"\n").map_err(error)?;
        file.sync_all().map_err(error)?;
        Ok((key, true))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Adapter {
    /// The kernel's WireGuard if it has it
    #[default]
    Auto,
    Kernel,
    Neptun,
}

/// What can be set for this machine in `meshyd.toml`
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub adapter: Adapter,
    pub interface: String,
    /// The routing table for mesh traffic
    pub table: u32,
    pub rule_priority: u32,
    /// Like `RUST_LOG`
    pub log: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            adapter: Adapter::Auto,
            interface: "meshy0".into(),
            table: 1000,
            rule_priority: 100,
            log: "info,telio=warn,neptun=warn".into(),
        }
    }
}

impl Settings {
    /// Without a path, the default file is used if it exists
    pub fn read(path: Option<&Path>) -> Result<Self, FileError> {
        let file = path.unwrap_or(Path::new(DEFAULT_CONFIG));
        let text = match fs::read_to_string(file) {
            Err(e) if e.kind() == ErrorKind::NotFound && path.is_none() => {
                debug!("there is no {DEFAULT_CONFIG}, using the defaults");
                return Ok(Self::default());
            }
            text => text.map_err(|e| FileError::new(file, e))?,
        };
        let settings: Self = toml::from_str(&text).map_err(|e| FileError::new(file, e))?;
        settings.check().map_err(|e| FileError::new(file, e))?;
        Ok(settings)
    }

    fn check(&self) -> Result<(), &'static str> {
        let name = &self.interface;
        let valid = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
        if name.is_empty() || name.len() > MAX_INTERFACE_NAME || !name.chars().all(valid) {
            return Err("interface: use 1 to 15 letters, digits, dashes, dots or underscores");
        }
        // The kernel's own tables: unspecified, default, main and local
        if matches!(self.table, 0 | 253..=255) {
            return Err("table: 0 and 253 to 255 are used by the system");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder that is removed at the end of the test
    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("meshyd-{}-{name}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn files(&self) -> NodeFiles {
            NodeFiles {
                network: self.0.join("network.toml"),
                key: self.0.join("state/key"),
            }
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_key_is_created_once_and_only_readable_by_its_owner() {
        let folder = Folder::new("key");
        let files = folder.files();
        let error = files.read_key().unwrap_err().to_string();
        assert!(error.contains("meshy init"), "{error}");

        let (key, new) = files.read_or_create_key().unwrap();
        assert!(new);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&files.key), 0o600);
        assert_eq!(mode(files.key.parent().unwrap()), 0o700);
        assert_eq!(files.read_or_create_key().unwrap(), (key.clone(), false));
        assert_eq!(files.read_key().unwrap(), key);
    }

    #[test]
    fn a_broken_key_is_not_replaced() {
        let folder = Folder::new("broken");
        let mut files = folder.files();
        files.key = folder.0.join("key");
        fs::write(&files.key, "hello").unwrap();
        assert!(files.read_or_create_key().is_err());
        assert_eq!(fs::read_to_string(&files.key).unwrap(), "hello");
    }

    #[test]
    fn network_problems_name_file_and_line() {
        let folder = Folder::new("network");
        let files = folder.files();
        assert!(files.read_network().is_err());
        fs::write(&files.network, "[[node]]\nname = 5\n").unwrap();
        let error = files.read_network().unwrap_err().to_string();
        assert!(error.contains("network.toml: line 2: "), "{error}");
    }

    #[test]
    fn settings_are_optional_unless_a_file_is_named() {
        assert_eq!(Settings::read(None).unwrap(), Settings::default());
        let folder = Folder::new("settings");
        let file = folder.0.join("meshyd.toml");
        assert!(Settings::read(Some(&file)).is_err());

        fs::write(&file, "adapter = \"neptun\"\ninterface = \"mesh1\"\n").unwrap();
        let settings = Settings::read(Some(&file)).unwrap();
        assert_eq!(settings.adapter, Adapter::Neptun);
        assert_eq!(settings.interface, "mesh1");
        assert_eq!(settings.table, 1000, "the rest keeps its default");
    }

    #[test]
    fn bad_settings_are_refused() {
        let folder = Folder::new("bad");
        let file = folder.0.join("meshyd.toml");
        for bad in [
            "colour = 1",
            "adapter = \"fast\"",
            "interface = \"\"",
            "interface = \"a name\"",
            "interface = \"sixteen-letters-\"",
            "table = 254",
        ] {
            fs::write(&file, bad).unwrap();
            assert!(Settings::read(Some(&file)).is_err(), "{bad}");
        }
    }
}

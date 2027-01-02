//! What can be set for `meshyd` on this machine.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use meshy_client::FileError;
use serde::Deserialize;
use tracing::debug;

const DEFAULT_CONFIG: &str = "/etc/meshy/meshyd.toml";
/// Of a tun interface or any other, without the final zero byte
const MAX_INTERFACE_NAME: usize = 15;

/// Where this machine's key and its network are kept
#[derive(Debug, Clone, clap::Args)]
pub struct StateFolder {
    #[arg(long, value_name = "FOLDER", default_value = "/var/lib/meshy")]
    pub state: PathBuf,
}

#[derive(Debug, Clone, clap::Args)]
pub struct SocketPath {
    /// Where the daemon can be reached
    #[arg(long, value_name = "FILE", default_value = "/run/meshy.sock")]
    pub socket: PathBuf,
}

impl SocketPath {
    /// The one for the user's clipboard, next to it
    pub fn clipboard(&self) -> PathBuf {
        let name = self.socket.file_stem().unwrap_or_default();
        let name = format!("{}-clipboard.sock", name.to_string_lossy());
        self.socket.with_file_name(name)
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
    /// The routing table for mesh traffic. The one after it is for networks behind nodes.
    pub table: u32,
    /// The two after it are for networks behind nodes
    pub rule_priority: u32,
    /// Like `RUST_LOG`
    pub log: String,
    /// Also offer services that are only useful to test little-meshy
    pub test_services: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            adapter: Adapter::Auto,
            interface: "meshy0".into(),
            table: 1000,
            rule_priority: 100,
            log: "info,telio=warn,neptun=warn,hickory=error".into(),
            test_services: false,
        }
    }
}

impl Settings {
    /// For networks behind other nodes
    pub fn networks_table(&self) -> u32 {
        self.table + 1
    }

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
        // The kernel's own tables: unspecified, default, main and local. We also use the next.
        if matches!(self.table, 0 | 252..=255 | u32::MAX) {
            return Err("table: 0 and 252 to 255 are used by the system");
        }
        // The kernel's rule for its main table has 32766, and ours have to come before
        if self.rule_priority > 32763 {
            return Err("rule_priority: use at most 32763");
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
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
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
            "table = 252",
            "table = 254",
            "table = 4294967295",
            "rule_priority = 32764",
        ] {
            fs::write(&file, bad).unwrap();
            assert!(Settings::read(Some(&file)).is_err(), "{bad}");
        }
    }
}

//! Notices at the start that the run before didn't end as it should.

use std::path::PathBuf;
use std::{fs, io};

use tracing::{debug, warn};

const BOOT: &str = "/proc/sys/kernel/random/boot_id";

/// A file that is only there while the daemon runs
pub struct Marker(PathBuf);

impl Marker {
    /// Returns how the last run ended, if it was a crash
    pub fn set(path: PathBuf) -> (Self, Option<String>) {
        let boot = fs::read_to_string(BOOT).unwrap_or_default();
        Self::set_for(path, &boot)
    }

    fn set_for(path: PathBuf, boot: &str) -> (Self, Option<String>) {
        let before = fs::read_to_string(&path).ok();
        let how = match before {
            None => None,
            Some(before) if before == boot => Some(
                "meshyd was killed, or ended because of an error or panic. \
                 The end of the run before has more."
                    .to_owned(),
            ),
            Some(_) => {
                debug!("the last run was ended by a reboot or a power cut");
                None
            }
        };
        if let Err(error) = fs::write(&path, boot) {
            warn!(path = %path.display(), %error, "a crash of this run won't be noticed");
        }
        (Self(path), how)
    }

    /// Everything went well. Without this, it counts as a crash.
    pub fn clear(self) -> io::Result<()> {
        fs::remove_file(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_crash_counts() {
        let path = std::env::temp_dir().join(format!("meshyd-{}-running", std::process::id()));
        let (_, how) = Marker::set_for(path.clone(), "a");
        assert_eq!(how, None, "the first run");
        let (marker, how) = Marker::set_for(path.clone(), "a");
        assert!(how.is_some());
        marker.clear().unwrap();
        let (_, how) = Marker::set_for(path.clone(), "a");
        assert_eq!(how, None, "it ended well");
        let (marker, how) = Marker::set_for(path, "b");
        assert_eq!(how, None, "the computer was started again");
        marker.clear().unwrap();
    }
}

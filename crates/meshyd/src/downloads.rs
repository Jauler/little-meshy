//! Where the service "files" puts what it receives: in a folder of one user, with only that
//! user's rights. See `doc/files.md`.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;

use meshy_core::services::{Config, Kind, ServiceOption};
use meshy_core::Cause;
use meshy_services::files::{numbered, Folder, Storage};
use nix::sys::statvfs::statvfs;
use nix::unistd::{geteuid, setfsgid, setfsuid, Uid, User};
use tracing::{debug, info};

use crate::people;

/// Unfinished files start with a dot, which hides them, and end with this
const UNFINISHED: &str = ".meshy-part";
/// More of the same name would be a mistake
const MOST_NUMBERS: u32 = 10_000;
/// In a notification
const MOST_NAMES: usize = 5;

pub struct Downloads {
    /// Unless the admin chooses another one
    user: String,
}

impl Downloads {
    #[allow(clippy::new_without_default)] // It looks at the system
    pub fn new() -> Self {
        Self {
            user: people::default_user(),
        }
    }
}

impl Storage for Downloads {
    fn options(&self) -> Vec<ServiceOption> {
        let folder = ServiceOption {
            name: "folder".into(),
            label: "Folder".into(),
            help: "Where they go. Empty means the user's folder for downloads.".into(),
            kind: Kind::Text {
                max_length: 200,
                default: String::new(),
            },
        };
        let user = people::option("Received files belong to this user.", &self.user);
        vec![user, folder]
    }

    fn open(&self, config: &Config) -> Result<Arc<dyn Folder>, Cause> {
        let user = people::chosen(config)?;
        let folder = config.get("folder").and_then(|v| v.as_str());
        let folder = folder.unwrap_or("").trim();
        let folder = as_user(&user, || prepare(&user, Path::new(folder)));
        let folder = folder.map_err(|e| format!("can't use the folder: {e}"))?;
        info!(user = user.name, folder = %folder.display(), "received files go there");
        Ok(Arc::new(UserFolder { user, folder }))
    }
}

/// Makes sure that it exists and can be used
fn prepare(user: &User, chosen: &Path) -> io::Result<PathBuf> {
    let folder = if chosen.as_os_str().is_empty() {
        let settings = fs::read_to_string(user.dir.join(".config/user-dirs.dirs"));
        let settings = settings.unwrap_or_else(|error| {
            debug!(%error, "the user hasn't named the folder for downloads");
            String::new()
        });
        downloads_folder(&settings, &user.dir)
    } else {
        chosen.to_owned()
    };
    let named = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", folder.display()));
    if !folder.is_absolute() {
        return Err(named(io::Error::other("it has to start with /")));
    }
    fs::create_dir_all(&folder).map_err(named)?;
    // Better now than when the first file arrives
    let test = unfinished(&folder, "test");
    File::create_new(&test).map_err(named)?;
    fs::remove_file(test)?;
    Ok(folder)
}

/// What desktops call it, in the user's language. The settings are lines like
/// `XDG_DOWNLOAD_DIR="$HOME/Downloads"`.
fn downloads_folder(settings: &str, home: &Path) -> PathBuf {
    let mut lines = settings.lines();
    let value = lines.find_map(|l| l.trim().strip_prefix("XDG_DOWNLOAD_DIR="));
    let value = value.map(|v| v.trim_matches('"').trim_end_matches('/'));
    match value.map(|v| (v, v.strip_prefix("$HOME/"))) {
        Some((_, Some(inside))) => home.join(inside),
        Some((absolute, None)) if absolute.starts_with('/') => absolute.into(),
        // Not set, or set to the home folder, which means that there is none
        _ => home.join("Downloads"),
    }
}

fn unfinished(folder: &Path, id: &str) -> PathBuf {
    folder.join(format!(".{id}{UNFINISHED}"))
}

/// Runs something with the user's rights to files instead of root's. Otherwise a user could
/// have root write anywhere, by putting a link in the place of the folder. An open file can be
/// written to from outside.
fn as_user<T: Send>(user: &User, work: impl FnOnce() -> io::Result<T> + Send) -> io::Result<T> {
    if geteuid() == user.uid {
        return work();
    }
    thread::scope(|scope| {
        // Linux keeps these per thread, and this one is only for this
        let thread = scope.spawn(|| {
            setfsgid(user.gid);
            setfsuid(user.uid);
            // They don't say whether they worked, only what was set before
            let nobody = Uid::from_raw(u32::MAX);
            if setfsuid(nobody) != user.uid {
                return Err(io::Error::other("can't take the user's rights"));
            }
            work()
        });
        let panicked = |_| Err(io::Error::other("storing the file panicked"));
        thread.join().unwrap_or_else(panicked)
    })
}

struct UserFolder {
    user: User,
    folder: PathBuf,
}

impl Folder for UserFolder {
    fn clean(&self) -> io::Result<()> {
        as_user(&self.user, || {
            for entry in fs::read_dir(&self.folder)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let is_ours = name.starts_with('.') && name.ends_with(UNFINISHED);
                if is_ours && entry.file_type()?.is_file() {
                    debug!(%name, "removing an unfinished file from before");
                    fs::remove_file(entry.path())?;
                }
            }
            Ok(())
        })
    }

    fn free(&self) -> io::Result<u64> {
        let disk = as_user(&self.user, || Ok(statvfs(&self.folder)?))?;
        let (blocks, size) = (disk.blocks_available(), disk.fragment_size());
        #[allow(clippy::useless_conversion)] // they have 32 bits on 32-bit ARM
        Ok(u64::from(blocks) * u64::from(size))
    }

    fn create(&self, id: &str, _: &str) -> io::Result<File> {
        as_user(&self.user, || {
            File::create_new(unfinished(&self.folder, id))
        })
    }

    fn keep(&self, id: &str, name: &str) -> io::Result<String> {
        as_user(&self.user, || {
            for number in 0..MOST_NUMBERS {
                let name = numbered(name, number);
                let path = self.folder.join(&name);
                // Takes the name, as renaming would replace a file that exists. There is a way
                // to rename without that, but not on every file system.
                match File::create_new(&path) {
                    Ok(_) => {
                        let renamed = fs::rename(unfinished(&self.folder, id), &path);
                        if renamed.is_err() {
                            let _ = fs::remove_file(&path);
                        }
                        return renamed.map(|()| name);
                    }
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
            }
            Err(io::Error::other("there are too many files with this name"))
        })
    }

    fn remove(&self, id: &str) -> io::Result<()> {
        as_user(&self.user, || fs::remove_file(unfinished(&self.folder, id)))
    }

    fn tell(&self, from: &str, names: &[String]) {
        let title = match names {
            [_] => format!("A file from {from}"),
            all => format!("{} files from {from}", all.len()),
        };
        if let Err(error) = notify(&self.user, &title, &list(names)) {
            debug!(%error, user = self.user.name, "can't show a notification");
        }
    }
}

/// The first few, one per line. Notifications can contain markup, so it's taken out.
fn list(names: &[String]) -> String {
    let mut lines: Vec<_> = names.iter().take(MOST_NAMES).cloned().collect();
    if names.len() > MOST_NAMES {
        lines.push(format!("and {} more", names.len() - MOST_NAMES));
    }
    let text = lines.join("\n");
    let text = text.replace('&', "&amp;").replace('<', "&lt;");
    text.replace('>', "&gt;")
}

/// On the user's desktop, if there is one
fn notify(user: &User, title: &str, text: &str) -> io::Result<()> {
    let bus = format!("/run/user/{}/bus", user.uid);
    if !Path::new(&bus).exists() {
        return Err(io::Error::other("nobody is logged in"));
    }
    let mut command = Command::new("timeout");
    command.args(["10", "notify-send", "--app-name=little-meshy"]);
    command.args(["--icon=folder-download", "--", title, text]);
    command.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={bus}"));
    command.env("HOME", &user.dir).stdin(Stdio::null());
    if geteuid() != user.uid {
        // Also drops root's other groups
        command.uid(user.uid.as_raw()).gid(user.gid.as_raw());
    }
    let output = command.output()?;
    if output.status.success() {
        return Ok(());
    }
    let problem = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(format!(
        "{}: {}",
        output.status,
        problem.trim()
    )))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::json;

    use super::*;

    struct Home(PathBuf);
    impl Home {
        fn new(name: &str) -> Self {
            let name = format!("meshyd-downloads-{}-{name}", std::process::id());
            let path = std::env::temp_dir().join(name);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn me() -> User {
        // The build container has no name for the user, and the tests run as root in there
        User::from_uid(geteuid()).unwrap().unwrap()
    }

    #[test]
    fn the_folder_for_downloads_can_have_another_name() {
        let home = Path::new("/home/a");
        for (settings, folder) in [
            ("", "/home/a/Downloads"),
            (
                "XDG_DOWNLOAD_DIR=\"$HOME/Atsisiuntimai\"",
                "/home/a/Atsisiuntimai",
            ),
            (
                "# XDG_DOWNLOAD_DIR=\"/x\"\nXDG_DOWNLOAD_DIR=\"/data/new/\"\n",
                "/data/new",
            ),
            ("XDG_DOWNLOAD_DIR=\"$HOME/\"", "/home/a/Downloads"),
        ] {
            assert_eq!(
                downloads_folder(settings, home),
                Path::new(folder),
                "{settings}"
            );
        }
    }

    #[test]
    fn files_get_a_free_name_and_nothing_unfinished_stays() {
        let home = Home::new("keep");
        let folder = home.0.join("new/folder");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(".old.meshy-part"), "half").unwrap();
        fs::write(folder.join(".hidden"), "mine").unwrap();
        fs::write(folder.join("a.txt"), "before").unwrap();
        let downloads = Downloads::new();
        let config = json!({"user": me().name, "folder": folder});
        let open = || downloads.open(config.as_object().unwrap()).unwrap();
        let place = open();
        place.clean().unwrap();
        assert!(place.free().unwrap() > 0);

        for id in ["1", "2"] {
            place
                .create(id, "a.txt")
                .unwrap()
                .write_all(id.as_bytes())
                .unwrap();
            // The admin changes something in the middle
            open();
            assert!(folder.join(format!(".{id}.meshy-part")).exists());
            let kept = place.keep(id, "a.txt").unwrap();
            assert_eq!(kept, format!("a ({id}).txt"));
        }
        place.create("3", "b.txt").unwrap();
        place.remove("3").unwrap();
        assert!(place.keep("3", "b.txt").is_err());

        let read = |name| fs::read_to_string(folder.join(name)).unwrap();
        assert_eq!(read("a.txt"), "before");
        assert_eq!(
            (read("a (1).txt"), read("a (2).txt")),
            ("1".into(), "2".into())
        );
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 4);
    }

    #[test]
    fn a_config_that_does_not_work_is_explained() {
        let downloads = Downloads::new();
        let open = |user: &str, folder: &str| {
            let config = json!({"user": user, "folder": folder});
            let opened = downloads.open(config.as_object().unwrap());
            opened.err().unwrap().to_string()
        };
        assert!(open("no-such-user", "").contains("no user \"no-such-user\""));
        assert!(open(&me().name, "relative").contains("has to start with /"));
        assert!(open(&me().name, "/dev/null/x").contains("/dev/null/x"));
    }

    #[test]
    fn notifications_show_the_first_names() {
        let names = |n: usize| (1..=n).map(|i| format!("<{i}>&")).collect::<Vec<_>>();
        assert_eq!(list(&names(2)), "&lt;1&gt;&amp;\n&lt;2&gt;&amp;");
        let many = list(&names(9));
        assert!(many.ends_with("\n&lt;5&gt;&amp;\nand 4 more"), "{many}");
    }

    #[test]
    fn the_defaults_fit_the_options() {
        for option in Downloads::new().options() {
            option.kind.check(&option.kind.default()).unwrap();
        }
    }
}

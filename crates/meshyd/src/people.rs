//! Which user of this machine a service works for. `meshyd` is root, but what services handle
//! belongs to a person.

use std::fs;

use meshy_core::services::{Config, Kind, ServiceOption};
use meshy_core::Cause;
use nix::unistd::{geteuid, User};
use tracing::debug;

const OPTION: &str = "user";
/// Those that people get, on Debian and most others
const PEOPLE: std::ops::Range<u32> = 1000..60_000;

/// Who it is unless the admin chooses somebody else
pub fn default_user() -> String {
    let users = fs::read_to_string("/etc/passwd").unwrap_or_else(|error| {
        debug!(%error, "can't read the list of users");
        String::new()
    });
    let user = first_person(&users).unwrap_or("root").to_owned();
    debug!(user, "services work for this user by default");
    user
}

/// The user of a machine that only one person uses. The list is in the format of `/etc/passwd`.
fn first_person(users: &str) -> Option<&str> {
    let people = users.lines().filter_map(|line| {
        let mut parts = line.split(':');
        let (name, id) = (parts.next()?, parts.nth(1)?.parse().ok()?);
        let shell = parts.nth(3)?;
        let can_log_in = !shell.ends_with("/nologin") && !shell.ends_with("/false");
        (PEOPLE.contains(&id) && can_log_in).then_some((id, name))
    });
    people.min().map(|(_, name)| name)
}

/// Lets the admin choose the user
pub fn option(help: &str, default: &str) -> ServiceOption {
    ServiceOption {
        name: OPTION.into(),
        label: "User".into(),
        help: help.into(),
        kind: Kind::Text {
            max_length: 32,
            default: default.into(),
        },
    }
}

/// The user that was chosen with the [`option`]
pub fn chosen(config: &Config) -> Result<User, Cause> {
    let name = config.get(OPTION).and_then(|v| v.as_str()).unwrap_or("");
    let name = name.trim();
    let user = User::from_name(name)?.ok_or_else(|| format!("there is no user \"{name}\""))?;
    let me = geteuid();
    if !me.is_root() && me != user.uid {
        return Err("only root can do this for other users".into());
    }
    Ok(user)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_person_is_the_default() {
        let users = "root:x:0:0:root:/root:/bin/bash\n\
                     nobody:x:65534:65534:nobody:/nonexistent:/usr/sbin/nologin\n\
                     backup:x:1000:1000::/var/backups:/usr/sbin/nologin\n\
                     second:x:1002:1002::/home/second:/bin/bash\n\
                     first:x:1001:1001:First,,,:/home/first:/usr/bin/zsh\n\
                     broken\n";
        assert_eq!(first_person(users), Some("first"));
        assert_eq!(first_person("root:x:0:0:root:/root:/bin/bash"), None);
    }
}

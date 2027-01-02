//! Tells systemd-resolved to ask our DNS server for the names of devices, and only for those.
//!
//! This setting belongs to our interface, so it disappears together with it. `resolvectl`
//! comes with systemd-resolved, and saves us a library for D-Bus.

use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use tokio::time::{timeout, Instant};
use tracing::{debug, trace};

use meshy_core::os::NameServer;
use meshy_core::Cause;

/// Each check runs programs, so it isn't done as often as for routes
const CHECK_EVERY: Duration = Duration::from_secs(30);
/// resolvectl itself waits much longer, and everything else would wait with it
const TIMEOUT: Duration = Duration::from_secs(3);

const NOT_ASKED: &str = "this computer doesn't ask systemd-resolved, see /etc/resolv.conf";

pub struct Resolved {
    interface: String,
    last: Option<Last>,
}

struct Last {
    /// Of the interface. Another one starts without our setting.
    index: u32,
    wanted: Option<NameServer>,
    at: Instant,
    /// Whether it was told, which has to be taken back
    told: bool,
    problem: Option<String>,
}

/// What can be asked for, and how it has to be answered
fn settings(wanted: &NameServer) -> [(&'static str, String); 3] {
    [
        ("dns", wanted.ip.to_string()),
        // With ~ it isn't added to names without a dot
        ("domain", format!("~{}", wanted.domain)),
        ("default-route", "no".into()),
    ]
}

/// Without the interface, which comes first: `Link 5 (meshy0): 100.64.0.2`
fn answer(output: &str) -> &str {
    let output = output.trim();
    output.split_once("): ").map_or("", |(_, value)| value)
}

/// Whether programs ask systemd-resolved, by what /etc/nsswitch.conf and /etc/resolv.conf say. It
/// may run without being asked. Only the first server counts, as the others are for when that one
/// doesn't answer.
fn is_asked(nsswitch: &str, resolv_conf: &str) -> bool {
    let words = |line: &str| -> Vec<String> {
        let line = line.split('#').next().unwrap_or_default();
        line.split_whitespace().map(Into::into).collect()
    };
    let by_libc = nsswitch.lines().map(words).any(|line| {
        line.first().is_some_and(|w| w == "hosts:") && line.iter().any(|w| w == "resolve")
    });
    let mut servers = resolv_conf.lines().map(words);
    let server = servers.find(|line| line.first().is_some_and(|w| w == "nameserver"));
    let server = server.and_then(|line| line.into_iter().nth(1));
    by_libc || matches!(server.as_deref(), Some("127.0.0.53" | "127.0.0.54"))
}

impl Resolved {
    pub fn new(interface: &str) -> Self {
        Self {
            interface: interface.into(),
            last: None,
        }
    }

    /// Returns whether something had to be changed
    pub async fn apply(&mut self, index: u32, wanted: Option<&NameServer>) -> Result<bool, Cause> {
        let same = |last: &&Last| last.index == index && last.wanted.as_ref() == wanted;
        let last = self.last.as_ref().filter(same);
        if let Some(last) = last.filter(|last| last.at.elapsed() < CHECK_EVERY) {
            let problem = last.problem.clone();
            return problem.map_or(Ok(false), |p| Err(p.into()));
        }
        let had_one = self
            .last
            .as_ref()
            .is_some_and(|last| last.index == index && last.told);
        let result = match wanted {
            Some(wanted) => self.set(wanted).await,
            None if had_one => self.run(&["revert"]).await.map(|_| true),
            None => Ok(false),
        };
        let told = wanted.is_some() && result.is_ok();
        let read = |path| std::fs::read_to_string(path).unwrap_or_default();
        let asked = || is_asked(&read("/etc/nsswitch.conf"), &read("/etc/resolv.conf"));
        let result = match result {
            Ok(_) if told && !asked() => Err(NOT_ASKED.into()),
            result => result,
        };
        self.last = Some(Last {
            index,
            wanted: wanted.cloned(),
            at: Instant::now(),
            told,
            problem: result.as_ref().err().map(ToString::to_string),
        });
        result
    }

    async fn set(&self, wanted: &NameServer) -> Result<bool, Cause> {
        let settings = settings(wanted);
        if self.has(&settings).await? {
            trace!("systemd-resolved knows our DNS server");
            return Ok(false);
        }
        debug!(
            ?wanted,
            "systemd-resolved doesn't use our DNS server, telling it"
        );
        // First, as from then on it may be asked. It can't do these, even if all others have to.
        self.run(&["dnssec", "no"]).await?;
        self.run(&["dnsovertls", "no"]).await?;
        // The domain before the server, or it would be asked for everything in between
        for (name, value) in settings.iter().rev() {
            self.run(&[name, value]).await?;
        }
        if !self.has(&settings).await? {
            return Err("systemd-resolved doesn't keep our DNS server".into());
        }
        Ok(true)
    }

    async fn has(&self, settings: &[(&str, String)]) -> Result<bool, Cause> {
        for (name, value) in settings {
            let output = self.run(&[name]).await?;
            if answer(&output) != value {
                debug!(name, output = output.trim(), "not as wanted");
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `resolvectl <what> <our interface> <value>`
    async fn run(&self, arguments: &[&str]) -> Result<String, Cause> {
        let (what, values) = arguments.split_first().ok_or("nothing to do")?;
        let mut command = Command::new("resolvectl");
        command.arg(what).arg(&self.interface).args(values);
        command.env("LC_ALL", "C").env("SYSTEMD_COLORS", "0");
        command.stdin(Stdio::null()).kill_on_drop(true);
        let output = timeout(TIMEOUT, command.output())
            .await
            .map_err(|_| "systemd-resolved doesn't answer")?
            .map_err(|e| format!("can't run resolvectl, which comes with systemd-resolved: {e}"))?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        let error = String::from_utf8_lossy(&output.stderr);
        let error = error.trim();
        debug!(?arguments, error, "resolvectl failed");
        Err(format!("is systemd-resolved running? It says: {error}").into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_read_without_the_interface() {
        assert_eq!(answer("Link 5 (meshy0): 100.64.0.2\n"), "100.64.0.2");
        assert_eq!(answer("Link 5 (meshy0): ~meshy\n"), "~meshy");
        assert_eq!(answer("Link 5 (meshy0):\n"), "");
        assert_eq!(answer(""), "");
    }

    #[test]
    fn programs_ask_it_in_two_ways() {
        let debian = "passwd: files\nhosts:\t\tfiles dns # resolve\n";
        let stub = "# nameserver 192.168.1.1\nsearch lan\nnameserver 127.0.0.53\n";
        assert!(is_asked(debian, stub));
        assert!(is_asked("", "nameserver\t127.0.0.54"));
        assert!(is_asked(
            "hosts: files resolve [!UNAVAIL=return] dns",
            "nameserver 192.168.1.1"
        ));
        for other in [
            "",
            "nameserver",
            "nameserver 192.168.1.1\nnameserver 127.0.0.53",
            "#nameserver 127.0.0.53",
        ] {
            assert!(!is_asked(debian, other), "{other}");
        }
    }

    /// There is no systemd-resolved where the tests run
    #[tokio::test(start_paused = true)]
    async fn a_problem_stays_until_the_next_check() {
        let mut resolved = Resolved::new("meshy0");
        let wanted = NameServer {
            ip: [100, 64, 0, 2].into(),
            domain: "meshy".into(),
        };
        assert!(!resolved.apply(1, None).await.unwrap());
        let first = resolved.apply(1, Some(&wanted)).await.unwrap_err();
        let at = |resolved: &Resolved| resolved.last.as_ref().unwrap().at;
        let checked = at(&resolved);
        let second = resolved.apply(1, Some(&wanted)).await.unwrap_err();
        assert_eq!(first.to_string(), second.to_string());
        assert_eq!(at(&resolved), checked, "not checked again");
        tokio::time::advance(CHECK_EVERY).await;
        assert!(resolved.apply(1, Some(&wanted)).await.is_err());
        assert!(at(&resolved) > checked);
        // Nothing was set, so there is nothing to take back
        assert!(!resolved.apply(1, None).await.unwrap());
    }
}

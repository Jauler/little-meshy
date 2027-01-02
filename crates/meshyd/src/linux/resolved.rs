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

pub struct Resolved {
    interface: String,
    last: Option<Last>,
}

struct Last {
    /// Of the interface. Another one starts without our setting.
    index: u32,
    wanted: Option<NameServer>,
    at: Instant,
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
        let had_one = self.last.as_ref().is_some_and(|last| {
            last.index == index && last.wanted.is_some() && last.problem.is_none()
        });
        let result = match wanted {
            Some(wanted) => self.set(wanted).await,
            None if had_one => self.run(&["revert"]).await.map(|_| true),
            None => Ok(false),
        };
        self.last = Some(Last {
            index,
            wanted: wanted.cloned(),
            at: Instant::now(),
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

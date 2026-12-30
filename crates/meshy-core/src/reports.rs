//! When a device reports a problem, and what it says about it. `meshy-client` keeps the logs
//! and sends them, the service "logs" collects them. See `doc/reports.md`.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;

use crate::engine::Seen;
use crate::keys::PublicKey;
use crate::status::{Link, Status};

/// A connection that changes this often...
const FLAPS: usize = 5;
/// ...within this time is reported
const WINDOW: Duration = Duration::from_secs(120);

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
/// Automatic reports for the same cause
const SAME: u64 = 6 * HOUR;
/// Automatic reports a day
const MANY: usize = 6;

/// Why there is a report
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Reason {
    /// By a person, with what they saw
    Asked { text: String },
    /// The path to another device keeps switching between direct and the relay
    Path { peer: String },
    /// The connection to the relay keeps getting lost
    Relay,
    /// The run before this one didn't end as it should
    Crash { how: String },
    /// Something was logged as an error
    Error { message: String, place: String },
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Asked { text } if text.is_empty() => f.write_str("asked for, without a text"),
            Self::Asked { text } => write!(f, "asked for: {text}"),
            Self::Path { peer } => write!(f, "the path to {peer} keeps switching"),
            Self::Relay => f.write_str("the relay connection keeps getting lost"),
            Self::Crash { how } => write!(f, "crashed: {how}"),
            Self::Error { message, .. } => write!(f, "error: {message}"),
        }
    }
}

/// The start of a report. The logs come after it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub reason: Reason,
    /// In UTC, for people
    pub time: String,
    pub version: String,
    /// Nothing while the device isn't in a network, or the program is about to end
    pub status: Option<Status>,
    /// What only this platform knows, such as errors of the network cards
    pub system: Value,
}

/// Which automatic reports there were, so that a lasting problem doesn't cause one after the
/// other. Kept in a file, as a device that crashes forgets everything else.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// The cause and the time, in seconds since 1970
    made: Vec<(String, u64)>,
}

impl Limits {
    /// Whether to make a report, which then counts
    pub fn allow(&mut self, reason: &Reason, now: u64) -> bool {
        let (cause, pause) = match reason {
            Reason::Asked { .. } => return true,
            Reason::Path { peer } => (format!("path {peer}"), SAME),
            Reason::Relay => ("relay".into(), SAME),
            Reason::Crash { .. } => ("crash".into(), SAME),
            Reason::Error { place, .. } => (format!("error {place}"), DAY),
        };
        // Those from the future are from before the clock was corrected
        self.made.retain(|(_, at)| *at <= now && now - at < DAY);
        let mut same = self.made.iter().filter(|(c, _)| *c == cause);
        if self.made.len() >= MANY || same.any(|(_, at)| now - at < pause) {
            return false;
        }
        self.made.push((cause, now));
        true
    }
}

/// Something that keeps changing
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flap {
    Path(PublicKey),
    Relay,
}

/// Notices connections that keep changing
#[derive(Default)]
pub struct Flaps {
    moves: u64,
    relay_connected: bool,
    /// When the relay connection was lost
    losses: Recent,
    paths: HashMap<PublicKey, Path>,
}

#[derive(Default)]
struct Path {
    /// The last one that was in use. Others only say that nothing is known.
    is_direct: Option<bool>,
    switches: Recent,
}

#[derive(Default)]
struct Recent(VecDeque<Instant>);

impl Recent {
    /// Whether that's too often. Then it starts over.
    fn add(&mut self, now: Instant) -> bool {
        self.0.retain(|at| now.duration_since(*at) < WINDOW);
        self.0.push_back(now);
        let often = self.0.len() >= FLAPS;
        if often {
            self.0.clear();
        }
        often
    }
}

impl Flaps {
    /// Call it for every change
    pub fn look(&mut self, seen: &Seen, now: Instant) -> Vec<Flap> {
        if self.moves != seen.moves {
            // Then changes are no surprise
            *self = Self {
                moves: seen.moves,
                ..Self::default()
            };
        }
        let mut flaps = vec![];
        let lost = self.relay_connected && !seen.links.relay_connected;
        self.relay_connected = seen.links.relay_connected;
        if lost && self.losses.add(now) {
            flaps.push(Flap::Relay);
        }
        for peer in &seen.links.peers {
            let is_direct = match peer.link {
                Link::Direct => true,
                Link::Relay => false,
                Link::Idle | Link::Offline => continue,
            };
            let path = self.paths.entry(peer.key).or_default();
            let before = path.is_direct.replace(is_direct);
            if before.is_some_and(|b| b != is_direct) && path.switches.add(now) {
                flaps.push(Flap::Path(peer.key));
            }
        }
        flaps
    }
}

/// "2026-12-30 12:05:09", in UTC, from seconds since 1970
pub fn utc(time: u64) -> String {
    let (days, secs) = (time / DAY, time % DAY);
    // Years that start in March have the leap day at the end. An era is 400 years.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let (month, next) = if month < 10 {
        (month + 3, 0)
    } else {
        (month - 9, 1)
    };
    let year = era * 400 + year + next;
    let (hour, minute, second) = (secs / HOUR, secs % HOUR / 60, secs % 60);
    format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::secret;
    use crate::transport::{Links, Peer};

    fn error(place: &str) -> Reason {
        let (message, place) = ("no".into(), place.into());
        Reason::Error { message, place }
    }

    fn path(peer: &str) -> Reason {
        Reason::Path { peer: peer.into() }
    }

    #[test]
    fn reasons_are_told_in_words() {
        let asked = |text: &str| Reason::Asked { text: text.into() };
        for (reason, words) in [
            (asked(""), "asked for, without a text"),
            (asked("slow"), "asked for: slow"),
            (path("nas"), "the path to nas keeps switching"),
            (Reason::Relay, "the relay connection keeps getting lost"),
            (Reason::Crash { how: "x".into() }, "crashed: x"),
            (error("a.rs:1"), "error: no"),
        ] {
            assert_eq!(reason.to_string(), words);
        }
    }

    #[test]
    fn a_lasting_problem_is_not_reported_again_and_again() {
        let mut limits = Limits::default();
        let now = 1_800_000_000;
        assert!(limits.allow(&path("nas"), now));
        assert!(!limits.allow(&path("nas"), now + SAME - 1));
        assert!(limits.allow(&path("phone"), now));
        assert!(limits.allow(&error("a"), now));
        assert!(limits.allow(&path("nas"), now + SAME));
        assert!(!limits.allow(&error("a"), now + SAME));
        assert!(limits.allow(&error("b"), now + SAME));

        assert!(limits.allow(&Reason::Relay, now + SAME));
        let crash = Reason::Crash { how: "x".into() };
        assert!(!limits.allow(&crash, now + SAME), "six are enough");
        let asked = Reason::Asked { text: "x".into() };
        assert!(limits.allow(&asked, now + SAME), "people always may");
        assert!(limits.allow(&crash, now + DAY), "the first ones are over");
        assert!(
            limits.allow(&crash, now - DAY),
            "the clock was wrong before"
        );
    }

    fn seen(relay_connected: bool, link: Link, moves: u64) -> Seen {
        let peer = Peer {
            key: secret(1).public(),
            link,
            endpoint: None,
        };
        let links = Links {
            relay_connected,
            peers: vec![peer],
            counters: HashMap::new(),
        };
        Seen { links, moves }
    }

    #[test]
    fn a_path_that_keeps_switching_is_noticed() {
        let start = Instant::now();
        let found = |links: &[Link], pause, moved: bool| {
            let mut flaps = Flaps::default();
            let looks = links.iter().enumerate().map(|(i, link)| {
                let moves = u64::from(moved && i >= 3);
                let now = start + Duration::from_secs(pause) * i as u32;
                flaps.look(&seen(true, *link, moves), now)
            });
            looks.flatten().collect::<Vec<_>>()
        };
        use Link::{Direct, Idle, Relay};
        let flapping = [Relay, Direct, Relay, Direct, Relay, Direct, Relay];
        let flap = [Flap::Path(secret(1).public())];
        assert_eq!(found(&flapping, 20, false), flap, "and only once");
        assert_eq!(found(&flapping, 31, false), [], "too slow");
        assert_eq!(found(&flapping, 20, true), [], "it moved in between");
        assert_eq!(
            found(&[Relay, Relay, Relay, Relay, Relay, Relay], 1, false),
            []
        );
        let quiet = [Direct, Idle, Direct, Idle, Direct, Idle, Direct];
        assert_eq!(found(&quiet, 1, false), []);
        let pauses = [Direct, Idle, Relay, Direct, Idle, Relay, Direct, Relay];
        assert_eq!(
            found(&pauses, 1, false),
            flap,
            "with quiet times in between"
        );
    }

    #[test]
    fn a_relay_connection_that_keeps_getting_lost_is_noticed() {
        let mut flaps = Flaps::default();
        let now = Instant::now();
        let mut look = |on| flaps.look(&seen(on, Link::Idle, 0), now);
        for _ in 0..4 {
            assert_eq!((look(true), look(false)), (vec![], vec![]));
        }
        assert_eq!((look(true), look(false)), (vec![], vec![Flap::Relay]));
        assert_eq!(
            (look(true), look(false)),
            (vec![], vec![]),
            "it starts over"
        );
    }

    #[test]
    fn times_can_be_read() {
        for (time, text) in [
            (0, "1970-01-01 00:00:00"),
            (951_782_400, "2000-02-29 00:00:00"),
            (1_798_632_309, "2026-12-30 12:05:09"),
            (1_798_761_599, "2026-12-31 23:59:59"),
            (1_835_395_200, "2028-02-29 00:00:00"),
        ] {
            assert_eq!(utc(time), text);
        }
    }
}

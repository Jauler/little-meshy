//! How members reach each other, and how fast they were lately, from what they report.

use std::net::SocketAddr;

use meshy_core::keys::PublicKey;
use meshy_core::status::Link;
use meshy_core::traffic::{Bytes, PeerTraffic, Traffic};
use serde::{Deserialize, Serialize};

use crate::store::Time;

/// Devices sometimes report again right away, and an average over seconds says little
const SHORTEST: Time = 30;

/// How a member reaches the others
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Links {
    #[cfg_attr(test, ts(type = "number"))]
    pub reported_at: Time,
    /// Over how many seconds speeds were measured. `None` if they aren't known yet.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub measured_secs: Option<Time>,
    pub peers: Vec<PeerLink>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PeerLink {
    #[cfg_attr(test, ts(type = "string"))]
    pub key: PublicKey,
    pub link: Link,
    /// Where packets go. Only known for direct links.
    pub endpoint: Option<SocketAddr>,
    /// The average since an earlier report, per second
    pub speed: Option<Bytes>,
}

/// What a member said last
pub struct Reported {
    pub links: Links,
    /// Where the next measurement begins
    start: (Time, Traffic),
}

impl Reported {
    pub fn new(traffic: Traffic, now: Time, before: Option<Self>) -> Self {
        // Totals of another run started over at some unknown moment
        let before = before.filter(|b| b.start.1.run == traffic.run);
        let links = |measured_secs, speed: &dyn Fn(&PeerTraffic) -> Option<Bytes>| Links {
            reported_at: now,
            measured_secs,
            peers: traffic.peers.iter().map(|p| link(p, speed(p))).collect(),
        };
        let Some(Self { links: old, start }) = before else {
            return Self {
                links: links(None, &|_| None),
                start: (now, traffic),
            };
        };
        let passed = now.saturating_sub(start.0);
        if passed < SHORTEST {
            let same = |p: &PeerTraffic| old.peers.iter().find(|o| o.key == p.key)?.speed;
            return Self {
                links: links(old.measured_secs, &same),
                start,
            };
        }
        let speed = |p: &PeerTraffic| {
            let earlier = start.1.peers.iter().find(|o| o.key == p.key)?;
            // `None` if the peer had left in between, and its totals started over
            let added = total(p).since(total(earlier))?;
            Some(Bytes {
                sent: added.sent / passed,
                received: added.received / passed,
            })
        };
        Self {
            links: links(Some(passed), &speed),
            start: (now, traffic),
        }
    }
}

fn total(peer: &PeerTraffic) -> Bytes {
    peer.direct.plus(peer.relayed)
}

fn link(peer: &PeerTraffic, speed: Option<Bytes>) -> PeerLink {
    PeerLink {
        key: peer.key,
        link: peer.link,
        endpoint: peer.endpoint,
        speed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(sent: u64, received: u64) -> Bytes {
        Bytes { sent, received }
    }

    /// Direct and relayed totals with each peer
    fn traffic(run: u64, peers: &[(u8, u64, u64)]) -> Traffic {
        let peer = |&(n, direct, relayed): &(u8, u64, u64)| PeerTraffic {
            key: [n; 32].into(),
            link: Link::Direct,
            endpoint: None,
            direct: bytes(direct, 0),
            relayed: bytes(0, relayed),
            peak: Bytes::default(),
        };
        let peers = peers.iter().map(peer).collect();
        Traffic { run, peers }
    }

    fn speeds(reported: &Reported) -> Vec<Option<Bytes>> {
        reported.links.peers.iter().map(|p| p.speed).collect()
    }

    #[test]
    fn speeds_are_averages_since_the_report_before() {
        let first = Reported::new(traffic(1, &[(1, 1000, 0)]), 100, None);
        assert_eq!(speeds(&first), [None]);
        assert_eq!(first.links.measured_secs, None);

        let peers = [(1, 4000, 600), (2, 5, 5)];
        let second = Reported::new(traffic(1, &peers), 400, Some(first));
        assert_eq!(speeds(&second), [Some(bytes(10, 2)), None], "2 is new");
        assert_eq!(second.links.measured_secs, Some(300));
        assert_eq!(second.links.reported_at, 400);

        let peers = [(1, 4000, 600), (2, 2, 0)];
        let third = Reported::new(traffic(1, &peers), 500, Some(second));
        assert_eq!(speeds(&third), [Some(bytes(0, 0)), None], "2 came back");
    }

    #[test]
    fn reports_soon_after_each_other_are_measured_together() {
        let first = Reported::new(traffic(1, &[(1, 0, 0)]), 100, None);
        let second = Reported::new(traffic(1, &[(1, 3000, 0)]), 400, Some(first));
        let third = Reported::new(traffic(1, &[(1, 9000, 0)]), 400, Some(second));
        assert_eq!(speeds(&third), [Some(bytes(10, 0))], "still the one before");
        let fourth = Reported::new(traffic(1, &[(1, 9000, 0)]), 429, Some(third));
        assert_eq!(speeds(&fourth), [Some(bytes(10, 0))]);
        assert_eq!(fourth.links.measured_secs, Some(300));
        assert_eq!(fourth.links.reported_at, 429);
        let fifth = Reported::new(traffic(1, &[(1, 9000, 0)]), 460, Some(fourth));
        assert_eq!(speeds(&fifth), [Some(bytes(100, 0))], "6000 in 60 s");
    }

    #[test]
    fn nothing_is_known_after_a_device_restarted() {
        let first = Reported::new(traffic(1, &[(1, 10, 0)]), 100, None);
        let second = Reported::new(traffic(2, &[(1, 99_999, 0)]), 400, Some(first));
        assert_eq!(speeds(&second), [None]);
        // Even if the clock went back
        let third = Reported::new(traffic(2, &[(1, 99_999, 0)]), 50, Some(second));
        assert_eq!(speeds(&third), [None]);
    }
}

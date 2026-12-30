//! Adds up what is exchanged with each peer, apart for direct and relayed paths.
//!
//! The transport only counts per peer. So its counters are read often, and what was added
//! counts for the path that was in use at the reading before.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::config::MeshPeer;
use crate::keys::PublicKey;
use crate::status::Link;
use crate::transport::Peer;

/// As WireGuard counts them, so with its own overhead and keepalives
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Bytes {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub sent: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub received: u64,
}

impl Bytes {
    fn map(self, other: Self, f: impl Fn(u64, u64) -> u64) -> Self {
        Self {
            sent: f(self.sent, other.sent),
            received: f(self.received, other.received),
        }
    }

    pub fn plus(self, other: Self) -> Self {
        self.map(other, u64::saturating_add)
    }

    /// `None` if one of them is lower than before
    pub fn since(self, before: Self) -> Option<Self> {
        Some(Self {
            sent: self.sent.checked_sub(before.sent)?,
            received: self.received.checked_sub(before.received)?,
        })
    }

    pub fn max(self, other: Self) -> Self {
        self.map(other, u64::max)
    }

    fn per_second(self, time: Duration) -> Self {
        let millis = u64::try_from(time.as_millis()).unwrap_or(u64::MAX).max(1);
        self.map(self, |bytes, _| bytes.saturating_mul(1000) / millis)
    }
}

/// What a device tells the hub. These are totals, so it doesn't matter if one gets lost or
/// arrives twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Traffic {
    /// Another one means that the totals started at zero
    pub run: u64,
    pub peers: Vec<PeerTraffic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerTraffic {
    pub key: PublicKey,
    /// At this moment
    pub link: Link,
    /// Where packets go. Only known for direct links.
    pub endpoint: Option<SocketAddr>,
    pub direct: Bytes,
    pub relayed: Bytes,
    /// The highest speed since the last report, per second
    pub peak: Bytes,
}

/// What is known about one peer
#[derive(Default)]
struct Totals {
    /// The transport's counters at the last reading
    counted: Bytes,
    is_direct: bool,
    direct: Bytes,
    relayed: Bytes,
    peak: Bytes,
    /// When the current measurement of the speed began, and what was added since then
    measuring: Option<(Instant, Bytes)>,
}

impl Totals {
    fn add(&mut self, bytes: Bytes, window: Duration, now: Instant) {
        let total = if self.is_direct {
            &mut self.direct
        } else {
            &mut self.relayed
        };
        *total = total.plus(bytes);

        // Nobody knows how long the first bytes took
        let Some((since, before)) = self.measuring else {
            self.measuring = Some((now, Bytes::default()));
            return;
        };
        let (took, bytes) = (now.duration_since(since), before.plus(bytes));
        self.measuring = Some((since, bytes));
        if took >= window {
            self.peak = self.peak.max(bytes.per_second(took));
            self.measuring = Some((now, Bytes::default()));
        }
    }
}

pub struct Meter {
    run: u64,
    peers: HashMap<PublicKey, Totals>,
}

impl Default for Meter {
    fn default() -> Self {
        // Only has to differ from other runs of this device, so a wrong clock doesn't matter
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let micros = now.unwrap_or_default().as_micros();
        Self {
            run: u64::try_from(micros).unwrap_or_default(),
            peers: HashMap::new(),
        }
    }
}

impl Meter {
    /// The transport starts over, and its counters with it
    pub fn restarted(&mut self) {
        for totals in self.peers.values_mut() {
            totals.counted = Bytes::default();
            totals.is_direct = false;
        }
    }

    pub fn count(
        &mut self,
        counters: &HashMap<PublicKey, Bytes>,
        links: &[Peer],
        window: Duration,
        now: Instant,
    ) {
        for (key, counted) in counters {
            let totals = self.peers.entry(*key).or_default();
            // They also start over when a peer is removed and added again
            let added = counted.since(totals.counted).unwrap_or(*counted);
            totals.add(added, window, now);
            totals.counted = *counted;
            totals.is_direct = links
                .iter()
                .any(|p| p.key == *key && p.link == Link::Direct);
        }
    }

    /// Forgets those who aren't in `peers`, and the highest speeds
    pub fn read(&mut self, peers: &[MeshPeer], links: &[Peer]) -> Traffic {
        let peers = peers.iter().map(|p| &p.node);
        self.peers
            .retain(|key, _| peers.clone().any(|p| p.key == *key));
        let peers = peers.map(|peer| {
            let totals = self.peers.entry(peer.key).or_default();
            let seen = links.iter().find(|p| p.key == peer.key);
            PeerTraffic {
                key: peer.key,
                link: seen.map(|p| p.link).unwrap_or_default(),
                endpoint: seen.and_then(|p| p.endpoint),
                direct: totals.direct,
                relayed: totals.relayed,
                peak: std::mem::take(&mut totals.peak),
            }
        });
        Traffic {
            run: self.run,
            peers: peers.collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{network, secret};

    const WINDOW: Duration = Duration::from_secs(10);

    fn bytes(sent: u64, received: u64) -> Bytes {
        Bytes { sent, received }
    }

    struct Test {
        meter: Meter,
        now: Instant,
    }

    impl Test {
        fn new() -> Self {
            let (meter, now) = (Meter::default(), Instant::now());
            Self { meter, now }
        }

        /// Peer 2 has this link and these counters, some seconds later
        fn count(&mut self, seconds: u64, link: Link, counted: Bytes) {
            self.now += Duration::from_secs(seconds);
            let key = secret(2).public();
            let links = [peer(link)];
            let counters = HashMap::from([(key, counted)]);
            self.meter.count(&counters, &links, WINDOW, self.now);
        }

        fn read(&mut self) -> PeerTraffic {
            let nodes = peers(2);
            self.meter
                .read(&nodes, &[peer(Link::Direct)])
                .peers
                .remove(0)
        }
    }

    /// The network of device 1 and this one, as device 1 sees it
    fn peers(n: u8) -> Vec<MeshPeer> {
        let mesh = network(&[1, n]).mesh_for(&secret(1).public());
        mesh.unwrap().peers
    }

    fn peer(link: Link) -> Peer {
        Peer {
            key: secret(2).public(),
            link,
            endpoint: "192.0.2.9:1".parse().ok(),
        }
    }

    #[tokio::test]
    async fn bytes_count_for_the_path_before() {
        let mut test = Test::new();
        test.count(0, Link::Relay, bytes(10, 20));
        test.count(5, Link::Direct, bytes(15, 30));
        test.count(5, Link::Direct, bytes(115, 230));
        test.count(5, Link::Offline, bytes(116, 230));
        test.count(5, Link::Idle, bytes(118, 233));
        let read = test.read();
        assert_eq!(read.relayed, bytes(17, 33));
        assert_eq!(read.direct, bytes(101, 200));
        assert_eq!(
            (read.link, read.endpoint),
            (Link::Direct, peer(Link::Direct).endpoint)
        );
    }

    #[tokio::test]
    async fn counters_may_start_over() {
        let mut test = Test::new();
        test.count(0, Link::Relay, bytes(100, 100));
        test.count(5, Link::Relay, bytes(120, 7));
        assert_eq!(test.read().relayed, bytes(220, 107), "the peer came back");
        // Without being told, this would look like 30 more
        test.meter.restarted();
        test.count(5, Link::Relay, bytes(150, 10));
        assert_eq!(test.read().relayed, bytes(370, 117));
    }

    #[tokio::test]
    async fn speed_is_the_highest_average_since_the_last_time() {
        let mut test = Test::new();
        test.count(0, Link::Relay, bytes(0, 0));
        test.count(1, Link::Relay, bytes(1_000, 0));
        assert_eq!(test.read().peak, bytes(0, 0), "too short to tell");
        test.count(9, Link::Relay, bytes(1_000, 500));
        test.count(20, Link::Relay, bytes(2_000, 40_500));
        assert_eq!(test.read().peak, bytes(100, 2_000));
        test.count(10, Link::Relay, bytes(2_000, 40_500));
        assert_eq!(test.read().peak, bytes(0, 0));
    }

    #[tokio::test]
    async fn only_peers_of_the_network_are_told() {
        let mut test = Test::new();
        test.count(0, Link::Relay, bytes(5, 5));
        let nodes = peers(3);
        let told = test.meter.read(&nodes, &[]);
        assert_eq!(told.peers.len(), 1);
        assert_eq!(told.peers[0].key, secret(3).public());
        assert_eq!(told.peers[0].link, Link::Offline);
        assert_eq!(test.read().relayed, bytes(0, 0), "forgotten");
        assert_eq!(told.run, test.meter.run);
        std::thread::sleep(Duration::from_millis(1));
        assert_ne!(told.run, Meter::default().run);
    }
}

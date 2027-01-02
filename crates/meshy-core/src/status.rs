//! What the user interfaces show.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};

use ipnet::Ipv4Net;
use serde::{Deserialize, Serialize};

use crate::config::Access;
use crate::keys::PublicKey;
use crate::manager::Provider;
use crate::os::Networks;
use crate::services::ServiceReport;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Link {
    /// No connection at the moment. The transport keeps trying.
    #[default]
    Offline,
    /// No recent traffic, so nobody knows whether it's reachable. The next packet tells.
    Idle,
    Relay,
    Direct,
}

impl fmt::Display for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Offline => "offline",
            Self::Idle => "idle",
            Self::Relay => "relay",
            Self::Direct => "direct",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerStatus {
    pub name: String,
    pub ip: Ipv4Addr,
    pub key: PublicKey,
    pub link: Link,
    /// Where packets go. Only known for direct links.
    pub endpoint: Option<SocketAddr>,
    /// What can be reached through it
    #[serde(default)]
    pub networks: Vec<Ipv4Net>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub name: String,
    pub ip: Ipv4Addr,
    pub key: PublicKey,
    /// The kind of tunnel, or nothing while it isn't running
    pub tunnel: Option<String>,
    pub relay_connected: bool,
    pub peers: Vec<PeerStatus>,
    /// What the names of devices end with. Nothing while they have none.
    #[serde(default)]
    pub top_level_domain: Option<String>,
    /// Why the newest settings aren't in use, but the ones before
    #[serde(default)]
    pub settings_problem: Option<String>,
    /// Those of this device that are turned on
    #[serde(default)]
    pub services: Vec<ServiceReport>,
    /// Who runs which services in the network, including this device
    #[serde(default)]
    pub providers: Vec<Provider>,
    /// What others can reach through this device
    #[serde(default)]
    pub gateway_to: Vec<Access>,
    /// What the system makes of the networks
    #[serde(default)]
    pub networks: Networks,
    /// What currently can't be done. It's retried until it works.
    pub problems: Vec<String>,
}

impl Status {
    /// Whether this device can reach others. Not that it does: they may all be off.
    pub fn is_connected(&self) -> bool {
        self.relay_connected || self.peers.iter().any(|p| p.link == Link::Direct)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::SecretKey;

    #[test]
    fn a_relay_or_a_direct_link_is_enough_to_be_connected() {
        let key = SecretKey::generate().unwrap().public();
        let status = |relay_connected, link| Status {
            name: "a".into(),
            ip: Ipv4Addr::LOCALHOST,
            key,
            tunnel: None,
            relay_connected,
            peers: vec![PeerStatus {
                name: "b".into(),
                ip: Ipv4Addr::LOCALHOST,
                key,
                link,
                endpoint: None,
                networks: vec![],
            }],
            top_level_domain: None,
            settings_problem: None,
            services: vec![],
            providers: vec![],
            gateway_to: vec![],
            networks: Networks::default(),
            problems: vec![],
        };
        assert!(status(true, Link::Offline).is_connected());
        assert!(status(false, Link::Direct).is_connected());
        // Left over from before the relay was lost
        assert!(!status(false, Link::Relay).is_connected());
        assert!(!status(false, Link::Idle).is_connected());
    }

    #[test]
    fn links_have_the_same_names_for_people_and_programs() {
        for link in [Link::Offline, Link::Idle, Link::Relay, Link::Direct] {
            assert_eq!(serde_json::to_string(&link).unwrap(), format!("\"{link}\""));
        }
        assert_eq!(format!("{:8}|", Link::Relay), "relay   |");
    }
}

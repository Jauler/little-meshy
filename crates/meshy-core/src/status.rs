//! What the user interfaces show.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};

use serde::{Deserialize, Serialize};

use crate::keys::PublicKey;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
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
    /// Why the newest settings aren't in use, but the ones before
    #[serde(default)]
    pub settings_problem: Option<String>,
    /// What currently can't be done. It's retried until it works.
    pub problems: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_have_the_same_names_for_people_and_programs() {
        for link in [Link::Offline, Link::Idle, Link::Relay, Link::Direct] {
            assert_eq!(serde_json::to_string(&link).unwrap(), format!("\"{link}\""));
        }
        assert_eq!(format!("{:8}|", Link::Relay), "relay   |");
    }
}

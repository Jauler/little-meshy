//! The network: every node and relay.

use std::net::Ipv4Addr;

use ipnet::Ipv4Net;
use serde::{Deserialize, Serialize};

use crate::keys::PublicKey;

/// All mesh addresses are in here
pub const MESH_NET: Ipv4Net = Ipv4Net::new_assert(Ipv4Addr::new(100, 64, 0, 0), 10);
/// Where libtelio sends STUN requests inside the tunnel to a relay. No node gets it.
pub const STUN_IP: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 4);
/// Inside the tunnel, so it doesn't depend on the ports in [`Stun`], and can't be one of them
pub const STUN_PORT: u16 = 3478;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub name: String,
    pub ip: Ipv4Addr,
    pub key: PublicKey,
}

/// The relay's public key isn't in here, because libtelio accepts any. Relays can't read
/// mesh traffic, and with TLS the certificate proves who they are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relay {
    pub host: String,
    pub ip: Ipv4Addr,
    pub port: u16,
    pub tls: bool,
    /// Without it, nodes behind different NATs only reach each other through the relay
    #[serde(default)]
    pub stun: Option<Stun>,
}

/// Tells nodes their public addresses, through WireGuard
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stun {
    pub key: PublicKey,
    /// For the socket that carries the mesh traffic
    pub port: u16,
    /// For the socket that looks for direct paths
    pub ping_port: u16,
}

/// As the hub sees it
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    pub nodes: Vec<Node>,
    pub relays: Vec<Relay>,
}

/// The network as one node sees it
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mesh {
    pub node: Node,
    pub peers: Vec<Node>,
    pub relays: Vec<Relay>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("no node in the network has the public key {0}")]
pub struct NotListed(pub PublicKey);

pub const NAME_RULE: &str = "a name has 1 to 63 lowercase letters, digits or dashes";

/// Whether a node can be called this, see [`NAME_RULE`]
pub fn is_name(name: &str) -> bool {
    let valid = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    (1..=63).contains(&name.len()) && name.chars().all(valid)
}

impl Network {
    /// The network as the node with this key sees it
    pub fn mesh_for(&self, key: &PublicKey) -> Result<Mesh, NotListed> {
        let (own, peers): (Vec<_>, Vec<_>) =
            self.nodes.iter().cloned().partition(|n| n.key == *key);
        let node = own.into_iter().next().ok_or(NotListed(*key))?;
        Ok(Mesh {
            node,
            peers,
            relays: self.relays.clone(),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::keys::SecretKey;

    /// A key that is the same in every run
    pub(crate) fn secret(n: u8) -> SecretKey {
        use base64::{engine::general_purpose::STANDARD, Engine};
        STANDARD.encode([n; 32]).parse().unwrap()
    }

    /// Nodes n1, n2... with the addresses 100.64.1.1, 100.64.1.2...
    pub(crate) fn network(nodes: &[u8]) -> Network {
        let node = |n: &u8| Node {
            name: format!("n{n}"),
            ip: [100, 64, 1, *n].into(),
            key: secret(*n).public(),
        };
        let relay = Relay {
            host: "relay.lan".into(),
            ip: [192, 0, 2, 1].into(),
            port: 443,
            tls: true,
            stun: None,
        };
        Network {
            nodes: nodes.iter().map(node).collect(),
            relays: vec![relay],
        }
    }

    #[test]
    fn names_fit_everywhere() {
        for good in ["a", "my-laptop-2", &"x".repeat(63)] {
            assert!(is_name(good), "{good}");
        }
        for bad in ["", "My-Laptop", "a b", "a.b", "é", &"x".repeat(64)] {
            assert!(!is_name(bad), "{bad}");
        }
    }

    #[test]
    fn a_node_finds_itself_by_its_key() {
        let mesh = network(&[1, 2, 3]).mesh_for(&secret(2).public()).unwrap();
        assert_eq!(mesh.node.name, "n2");
        let peers: Vec<_> = mesh.peers.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(peers, ["n1", "n3"]);
        assert_eq!(mesh.relays.len(), 1);
    }

    #[test]
    fn an_unlisted_key_is_reported() {
        let key = secret(9).public();
        let error = network(&[1]).mesh_for(&key).unwrap_err();
        assert_eq!(error, NotListed(key));
        assert!(error.to_string().contains(&key.to_string()));
    }
}

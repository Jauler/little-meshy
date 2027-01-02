//! The network: every node and relay.

use std::net::Ipv4Addr;

use ipnet::Ipv4Net;
use serde::{Deserialize, Serialize};

use crate::keys::PublicKey;

/// All mesh addresses are in here
pub const MESH_NET: Ipv4Net = Ipv4Net::new_assert(Ipv4Addr::new(100, 64, 0, 0), 10);
/// Where libtelio sends STUN requests inside the tunnel to a relay. No node gets it.
pub const STUN_IP: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 4);
/// Where libtelio answers lookups of names inside the tunnel. No node gets it.
pub const DNS_IP: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 2);
/// Inside the tunnel, so it doesn't depend on the ports in [`Stun`], and can't be one of them
pub const STUN_PORT: u16 = 3478;

/// Only networks in these can be reached through a gateway
const PRIVATE: [Ipv4Net; 3] = [
    Ipv4Net::new_assert(Ipv4Addr::new(10, 0, 0, 0), 8),
    Ipv4Net::new_assert(Ipv4Addr::new(172, 16, 0, 0), 12),
    Ipv4Net::new_assert(Ipv4Addr::new(192, 168, 0, 0), 16),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub name: String,
    pub ip: Ipv4Addr,
    pub key: PublicKey,
}

/// When a pair of devices uses a direct path
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Direct {
    /// While there is traffic. Otherwise it rests on the relay.
    #[default]
    Busy,
    Always,
    Never,
}

/// Two devices that don't use direct paths like all others. It's one entry for both, so they
/// can't disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pair {
    pub devices: [PublicKey; 2],
    pub direct: Direct,
}

/// Lets devices into a network behind another one, the gateway
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub network: Ipv4Net,
    pub gateway: PublicKey,
    /// Who may use it, or nothing for all
    pub devices: Option<Vec<PublicKey>>,
}

impl Route {
    /// The gateway reaches the network by itself
    pub fn applies_to(&self, key: &PublicKey) -> bool {
        let devices = self.devices.as_ref();
        *key != self.gateway && devices.is_none_or(|d| d.contains(key))
    }
}

/// A network that a node lets others into
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Access {
    pub network: Ipv4Net,
    /// The mesh addresses of those who may
    pub from: Vec<Ipv4Addr>,
}

/// Another node, as one node sees it
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshPeer {
    #[serde(flatten)]
    pub node: Node,
    /// Older hubs don't send it
    #[serde(default)]
    pub direct: Direct,
    /// What can be reached through it
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub networks: Vec<Ipv4Net>,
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
    pub pairs: Vec<Pair>,
    pub routes: Vec<Route>,
    pub relays: Vec<Relay>,
}

/// The network as one node sees it
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mesh {
    pub node: Node,
    pub peers: Vec<MeshPeer>,
    pub relays: Vec<Relay>,
    /// What others can reach through this node
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gateway_to: Vec<Access>,
}

impl Mesh {
    /// Removes networks that the hub should have refused, and returns them. A bad one makes
    /// libtelio skip the whole peer, and nobody may turn a gateway into a way to the internet.
    pub fn drop_bad_networks(&mut self) -> Vec<Ipv4Net> {
        let mut bad = vec![];
        let mut is_good = |network: Ipv4Net| {
            let good = private(network) == Ok(network);
            if !good {
                bad.push(network);
            }
            good
        };
        for peer in &mut self.peers {
            peer.networks.retain(|n| is_good(*n));
        }
        self.gateway_to.retain(|a| is_good(a.network));
        bad
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0} isn't inside a private network: 10.0.0.0/8, 172.16.0.0/12 or 192.168.0.0/16")]
pub struct NotPrivate(pub Ipv4Net);

/// The network without host bits, if others may be let into it
pub fn private(network: Ipv4Net) -> Result<Ipv4Net, NotPrivate> {
    let network = network.trunc();
    let is_private = PRIVATE.iter().any(|p| p.contains(&network));
    is_private.then_some(network).ok_or(NotPrivate(network))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("no node in the network has the public key {0}")]
pub struct NotListed(pub PublicKey);

pub const NAME_RULE: &str = "a name has 1 to 63 lowercase letters, digits or dashes, with no \
     dash at either end, and doesn't start with xn--";

/// Whether a node can be called this, see [`NAME_RULE`]. Hubs up to version 0.5.0 also allowed
/// dashes at the ends and xn--, which libtelio's DNS server refuses.
pub fn is_name(name: &str) -> bool {
    let valid = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    let at_end = name.starts_with('-') || name.ends_with('-') || name.starts_with("xn--");
    (1..=63).contains(&name.len()) && name.chars().all(valid) && !at_end
}

impl Network {
    /// The network as the node with this key sees it
    pub fn mesh_for(&self, key: &PublicKey) -> Result<Mesh, NotListed> {
        let (own, others): (Vec<_>, Vec<_>) =
            self.nodes.iter().cloned().partition(|n| n.key == *key);
        let node = own.into_iter().next().ok_or(NotListed(*key))?;
        let peers = others.iter().map(|node| MeshPeer {
            node: node.clone(),
            direct: self.direct(key, &node.key),
            networks: self.networks(key, &node.key),
        });
        let own = self.routes.iter().filter(|r| r.gateway == *key);
        let gateway_to = own.map(|route| Access {
            network: route.network,
            from: others
                .iter()
                .filter(|n| route.applies_to(&n.key))
                .map(|n| n.ip)
                .collect(),
        });
        Ok(Mesh {
            node,
            peers: peers.collect(),
            relays: self.relays.clone(),
            gateway_to: gateway_to.collect(),
        })
    }

    /// What `key` reaches through `gateway`
    fn networks(&self, key: &PublicKey, gateway: &PublicKey) -> Vec<Ipv4Net> {
        let routes = self.routes.iter();
        let routes = routes.filter(|r| r.gateway == *gateway && r.applies_to(key));
        routes.map(|r| r.network).collect()
    }

    fn direct(&self, one: &PublicKey, other: &PublicKey) -> Direct {
        let mut pairs = self.pairs.iter();
        let pair = pairs.find(|p| p.devices == [*one, *other] || p.devices == [*other, *one]);
        pair.map(|p| p.direct).unwrap_or_default()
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
            pairs: vec![],
            routes: vec![],
            relays: vec![relay],
        }
    }

    #[test]
    fn names_fit_everywhere() {
        for good in ["a", "my-laptop-2", "7", "a--b", &"x".repeat(63)] {
            assert!(is_name(good), "{good}");
        }
        for bad in [
            "",
            "My-Laptop",
            "a b",
            "a.b",
            "é",
            "-a",
            "a-",
            "-",
            "xn--a",
            &"x".repeat(64),
        ] {
            assert!(!is_name(bad), "{bad}");
        }
    }

    #[test]
    fn a_node_finds_itself_by_its_key() {
        let mesh = network(&[1, 2, 3]).mesh_for(&secret(2).public()).unwrap();
        assert_eq!(mesh.node.name, "n2");
        let peers: Vec<_> = mesh.peers.iter().map(|p| p.node.name.as_str()).collect();
        assert_eq!(peers, ["n1", "n3"]);
        assert_eq!(mesh.relays.len(), 1);
    }

    #[test]
    fn both_ends_of_a_pair_get_the_same() {
        let mut network = network(&[1, 2, 3]);
        network.pairs = vec![Pair {
            devices: [secret(3).public(), secret(1).public()],
            direct: Direct::Always,
        }];
        let of = |n| {
            let mesh = network.mesh_for(&secret(n).public()).unwrap();
            mesh.peers.iter().map(|p| p.direct).collect::<Vec<_>>()
        };
        assert_eq!(of(1), [Direct::Busy, Direct::Always]);
        assert_eq!(of(2), [Direct::Busy, Direct::Busy]);
        assert_eq!(of(3), [Direct::Always, Direct::Busy]);
    }

    pub(crate) fn net(text: &str) -> Ipv4Net {
        text.parse().unwrap()
    }

    /// `devices` may use a network behind a gateway
    pub(crate) fn route(network: &str, gateway: u8, devices: Option<&[u8]>) -> Route {
        let key = |n: &u8| secret(*n).public();
        Route {
            network: net(network),
            gateway: key(&gateway),
            devices: devices.map(|d| d.iter().map(key).collect()),
        }
    }

    #[test]
    fn a_route_exists_only_for_its_devices_and_its_gateway() {
        let mut network = network(&[1, 2, 3, 4]);
        network.routes = vec![
            route("192.168.1.0/24", 2, Some(&[1])),
            // The same network somewhere else
            route("192.168.1.0/24", 3, Some(&[4])),
            route("10.0.0.0/8", 3, None),
            // Its devices were removed
            route("172.16.0.0/16", 2, Some(&[])),
        ];
        let of = |n| network.mesh_for(&secret(n).public()).unwrap();
        let networks = |n| {
            let of_peer = |p: MeshPeer| p.networks.into_iter().map(move |n| (p.node.ip, n));
            of(n)
                .peers
                .into_iter()
                .flat_map(of_peer)
                .collect::<Vec<_>>()
        };
        let ip = |n: u8| Ipv4Addr::new(100, 64, 1, n);
        let big = (ip(3), net("10.0.0.0/8"));
        assert_eq!(networks(1), [(ip(2), net("192.168.1.0/24")), big]);
        assert_eq!(networks(2), [big]);
        assert_eq!(networks(3), []);
        assert_eq!(networks(4), [(ip(3), net("192.168.1.0/24")), big]);

        let access = |network, from: &[u8]| Access {
            network: net(network),
            from: from.iter().map(|n| ip(*n)).collect(),
        };
        assert_eq!(of(1).gateway_to, []);
        let expected = [access("192.168.1.0/24", &[1]), access("172.16.0.0/16", &[])];
        assert_eq!(of(2).gateway_to, expected);
        let expected = [
            access("192.168.1.0/24", &[4]),
            access("10.0.0.0/8", &[1, 2, 4]),
        ];
        assert_eq!(of(3).gateway_to, expected);
    }

    #[test]
    fn only_private_networks_can_be_behind_a_gateway() {
        for (given, used) in [
            ("192.168.32.5/24", "192.168.32.0/24"),
            ("192.168.32.5/32", "192.168.32.5/32"),
            ("10.0.0.0/8", "10.0.0.0/8"),
            ("172.31.0.0/16", "172.31.0.0/16"),
        ] {
            assert_eq!(private(net(given)), Ok(net(used)));
        }
        for bad in [
            "0.0.0.0/0",
            "8.8.8.8/32",
            "10.0.0.0/7",
            "172.32.0.0/16",
            "100.64.1.2/32",
        ] {
            let error = private(net(bad)).unwrap_err().to_string();
            assert!(error.starts_with(&net(bad).trunc().to_string()), "{error}");
        }
    }

    #[test]
    fn bad_networks_are_dropped_and_told() {
        let mut network = network(&[1, 2]);
        network.routes = vec![
            route("192.168.1.0/24", 2, None),
            route("0.0.0.0/0", 2, None),
            route("10.1.0.0/16", 1, None),
            route("10.1.0.1/16", 1, None),
        ];
        let mut mesh = network.mesh_for(&secret(1).public()).unwrap();
        let bad = [net("0.0.0.0/0"), net("10.1.0.1/16")];
        assert_eq!(mesh.drop_bad_networks(), bad);
        assert_eq!(mesh.peers[0].networks, [net("192.168.1.0/24")]);
        assert_eq!(mesh.gateway_to.len(), 1);
        assert_eq!(mesh.gateway_to[0].network, net("10.1.0.0/16"));
        assert_eq!(mesh.drop_bad_networks(), []);
    }

    #[test]
    fn older_and_newer_versions_understand_each_other() {
        let mesh = network(&[1, 2]).mesh_for(&secret(1).public()).unwrap();
        // What older ones send and expect
        let node = &mesh.peers[0].node;
        let old = serde_json::to_string(node).unwrap();
        assert_eq!(
            serde_json::from_str::<MeshPeer>(&old).unwrap(),
            mesh.peers[0]
        );
        let new = serde_json::to_string(&mesh.peers[0]).unwrap();
        assert_eq!(serde_json::from_str::<Node>(&new).unwrap(), *node);
    }

    #[test]
    fn an_unlisted_key_is_reported() {
        let key = secret(9).public();
        let error = network(&[1]).mesh_for(&key).unwrap_err();
        assert_eq!(error, NotListed(key));
        assert!(error.to_string().contains(&key.to_string()));
    }
}

//! Translates between our types and libtelio's.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;

use serde::Deserialize;
use serde_json::Value;

use telio_core::crypto::PublicKey;
use telio_core::telio_model::config::{Config, DirectMode, Peer, PeerBase, RelayState, Server};
use telio_core::telio_model::features::{Features, PathType};
use telio_core::telio_model::mesh;

use meshy_core::config::{is_name, Direct, Mesh, MeshPeer, Node, Relay, STUN_PORT};
use meshy_core::status::Link;
use meshy_core::traffic::Bytes;
use meshy_core::transport::Names;
use meshy_core::{keys, transport};

/// libtelio ignores names it doesn't know, so a wrong one has no effect
pub fn features(features: &Value) -> Result<Features, serde_json::Error> {
    Features::deserialize(features)
}

/// libtelio refuses names that don't end with its top-level domain, so without `names` its DNS
/// server has to be off.
pub fn config(mesh: &Mesh, names: Option<&Names>) -> Config {
    let servers = mesh.relays.iter().zip(1..).map(|(r, n)| server(r, n));
    Config {
        this: base(&mesh.node, names),
        peers: Some(mesh.peers.iter().map(|p| peer_config(p, names)).collect()),
        derp_servers: Some(servers.collect()),
        dns: None,
    }
}

pub fn upstream(names: &Names) -> Vec<IpAddr> {
    names.upstream.iter().copied().map(Into::into).collect()
}

fn base(node: &Node, names: Option<&Names>) -> PeerBase {
    let hostname = match names {
        None => node.name.clone(),
        Some(names) if is_name(&node.name) => format!("{}.{}", node.name, names.domain),
        // From an older hub. libtelio would refuse the whole mesh because of it, so only this
        // node can't be found by its name.
        Some(names) => {
            let ip = node.ip.to_string().replace('.', "-");
            format!("{ip}.{}", names.domain)
        }
    };
    PeerBase {
        identifier: node.key.to_string(),
        public_key: PublicKey(*node.key.as_bytes()),
        hostname: hostname.into(),
        ip_addresses: Some(vec![node.ip.into()]),
        nickname: None,
    }
}

fn peer_config(peer: &MeshPeer, names: Option<&Names>) -> Peer {
    Peer {
        base: base(&peer.node, names),
        direct_mode: match peer.direct {
            Direct::Busy => DirectMode::OnDemand,
            Direct::Always => DirectMode::Always,
            Direct::Never => DirectMode::Never,
        },
        routed_subnets: peer.networks.iter().copied().map(Into::into).collect(),
        is_local: true,
        // Only takes effect with libtelio's firewall, which isn't built in
        allow_incoming_connections: true,
        ..Default::default()
    }
}

/// `config` without the networks that another peer has at the moment, or `None` if there are none
pub fn without_moved(config: &Config, current: &[mesh::Node]) -> Option<Config> {
    let mut config = config.clone();
    let mut moved = false;
    for peer in config.peers.iter_mut().flatten() {
        let key = peer.base.public_key;
        let others = || current.iter().filter(|n| n.public_key != key);
        peer.routed_subnets.retain(|network| {
            let stays = !others().any(|n| n.allowed_ips.contains(network));
            moved |= !stays;
            stays
        });
    }
    moved.then_some(config)
}

/// libtelio tries relays in the order of their weight, which is the order in the file
fn server(relay: &Relay, weight: u32) -> Server {
    let stun = relay.stun.as_ref();
    Server {
        region_code: "meshy".into(),
        name: relay.host.clone(),
        hostname: relay.host.clone(),
        ipv4: relay.ip,
        relay_port: relay.port,
        // The relay itself doesn't need one, see below
        public_key: stun.map_or_else(|| relay_id(relay), |s| PublicKey(*s.key.as_bytes())),
        stun_port: stun.map_or(0, |s| s.port),
        stun_ping_port: stun.map_or(0, |s| s.ping_port),
        stun_plaintext_port: stun.map_or(0, |_| STUN_PORT),
        weight,
        use_plain_text: !relay.tls,
        ..Default::default()
    }
}

/// libtelio wants a public key for each relay, but only tells them apart by it. It accepts
/// whatever key the relay presents.
fn relay_id(relay: &Relay) -> PublicKey {
    let mut id = [0; 32];
    let address = relay
        .ip
        .octets()
        .into_iter()
        .chain(relay.port.to_be_bytes());
    for (byte, value) in id.iter_mut().zip(address) {
        *byte = value;
    }
    PublicKey(id)
}

pub fn peer(node: &mesh::Node) -> transport::Peer {
    let link = match (node.state, node.path) {
        (mesh::NodeState::Connected, PathType::Direct) => Link::Direct,
        (mesh::NodeState::Connected, PathType::Relay) => Link::Relay,
        // libtelio never gives up, so a node that is off is "connecting" forever
        (mesh::NodeState::Connecting | mesh::NodeState::Disconnected, _) => Link::Offline,
    };
    transport::Peer {
        key: node.public_key.0.into(),
        link,
        // For the relay it's a local address inside libtelio
        endpoint: node.endpoint.filter(|_| link == Link::Direct),
    }
}

/// libtelio has received bytes first
pub fn counters(traffic: HashMap<PublicKey, (u64, u64)>) -> HashMap<keys::PublicKey, Bytes> {
    let traffic = traffic.into_iter();
    let counters = traffic.map(|(key, (received, sent))| (key.0.into(), Bytes { sent, received }));
    counters.collect()
}

/// libtelio reports relays only through events, so their state has to be remembered
#[derive(Default)]
pub struct ConnectedRelays(HashSet<PublicKey>);

impl ConnectedRelays {
    pub fn update(&mut self, relay: &Server) {
        if relay.conn_state == RelayState::Connected {
            self.0.insert(relay.public_key);
        } else {
            self.0.remove(&relay.public_key);
        }
    }

    pub fn any(&self) -> bool {
        !self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshy_core::config::Stun;
    use meshy_core::settings::Settings;

    fn node(n: u8) -> Node {
        Node {
            name: format!("n{n}"),
            ip: [100, 64, 1, n].into(),
            key: [n; 32].into(),
        }
    }

    fn relay(n: u8, tls: bool) -> Relay {
        Relay {
            host: format!("relay{n}"),
            ip: [192, 0, 2, n].into(),
            port: 8765,
            tls,
            stun: None,
        }
    }

    /// Everything in `ours` is also in `theirs`
    fn assert_contains(theirs: &Value, ours: &Value, path: &str) {
        match ours {
            Value::Object(ours) => {
                for (name, value) in ours {
                    let theirs = theirs.get(name);
                    let path = format!("{path}.{name}");
                    let theirs = theirs.unwrap_or_else(|| panic!("libtelio has no {path}"));
                    assert_contains(theirs, value, &path);
                }
            }
            Value::Array(ours) => {
                let theirs = theirs.as_array().unwrap();
                assert_eq!(theirs.len(), ours.len(), "{path}");
                assert!(ours.iter().all(|o| theirs.contains(o)), "{path}");
            }
            ours => assert_eq!(theirs, ours, "{path}"),
        }
    }

    #[test]
    fn libtelio_knows_all_our_settings() {
        let ours = Settings {
            keepalive_relayed_secs: 25,
            multicast: true,
            ..Default::default()
        };
        let ours = ours.features();
        let theirs = features(&ours).unwrap();
        let theirs = serde_json::to_value(theirs).unwrap();
        assert_contains(&theirs, &ours, "");
        assert!(features(&serde_json::json!({"wireguard": 5})).is_err());
    }

    #[test]
    fn the_whole_mesh_is_handed_over() {
        let peer = |(n, direct)| MeshPeer {
            node: node(n),
            direct,
            networks: vec![format!("10.{n}.0.0/16").parse().unwrap()],
        };
        let peers = [(2, Direct::Busy), (3, Direct::Always), (4, Direct::Never)];
        let mesh = Mesh {
            node: node(1),
            peers: peers.map(peer).into(),
            relays: vec![relay(8, true), relay(9, false)],
            gateway_to: vec![],
        };
        assert_eq!(config(&mesh, None).this.hostname.0.to_string(), "n1");
        let names = Names {
            domain: "meshy".into(),
            upstream: vec![],
        };
        let config = config(&mesh, Some(&names));
        assert_eq!(config.this.public_key.0, [1; 32]);
        assert_eq!(config.this.hostname.0.to_string(), "n1.meshy");
        let peers = config.peers.unwrap();
        let modes: Vec<_> = peers.iter().map(|p| p.direct_mode).collect();
        use DirectMode::*;
        assert_eq!(modes, [OnDemand, Always, Never]);
        assert_eq!(peers[1].public_key.0, [3; 32]);
        assert_eq!(peers[1].hostname.0.to_string(), "n3.meshy");
        assert_eq!(peers[1].ip_addresses, Some(vec![node(3).ip.into()]));
        assert_eq!(peers[1].routed_subnets, ["10.3.0.0/16".parse().unwrap()]);

        let servers = config.derp_servers.unwrap();
        assert_eq!(servers[0].get_address(), "https://relay8:8765");
        assert_eq!(servers[1].get_address(), "http://relay9:8765");
        assert!(servers[0].weight < servers[1].weight);
        assert_ne!(servers[0].public_key, servers[1].public_key);
        assert_eq!((servers[0].stun_port, servers[0].stun_ping_port), (0, 0));
    }

    #[test]
    fn only_moved_networks_are_taken_away() {
        let [one, two, three] = [1, 2, 3].map(|n| format!("10.{n}.0.0/16").parse().unwrap());
        let peer = |(n, networks)| MeshPeer {
            node: node(n),
            direct: Direct::Busy,
            networks,
        };
        let mesh = Mesh {
            node: node(1),
            peers: [(2, vec![one, two]), (3, vec![three])].map(peer).into(),
            relays: vec![],
            gateway_to: vec![],
        };
        let wanted = config(&mesh, None);
        let current = |two_is_at: u8| {
            [(2, one), (two_is_at, two)].map(|(n, network)| mesh::Node {
                public_key: PublicKey([n; 32]),
                allowed_ips: vec![network.into()],
                ..Default::default()
            })
        };
        assert!(without_moved(&wanted, &current(2)).is_none());
        let peers = without_moved(&wanted, &current(3)).unwrap().peers.unwrap();
        assert_eq!(peers[0].routed_subnets, [one.into()]);
        assert_eq!(peers[1].routed_subnets, [three.into()]);
    }

    #[test]
    fn stun_needs_the_key_and_all_ports() {
        let relay = Relay {
            stun: Some(Stun {
                key: [5; 32].into(),
                port: 3479,
                ping_port: 3480,
            }),
            ..relay(1, true)
        };
        let server = server(&relay, 1);
        assert_eq!(server.public_key.0, [5; 32]);
        assert_eq!((server.stun_port, server.stun_ping_port), (3479, 3480));
        assert_eq!(server.stun_plaintext_port, STUN_PORT);
    }

    #[test]
    fn links_follow_state_and_path() {
        use mesh::NodeState::*;
        let endpoint = "192.0.2.1:1".parse().ok();
        for (state, path, link) in [
            (Connected, PathType::Direct, Link::Direct),
            (Connected, PathType::Relay, Link::Relay),
            (Connecting, PathType::Relay, Link::Offline),
            (Disconnected, PathType::Direct, Link::Offline),
        ] {
            let node = mesh::Node {
                public_key: PublicKey([7; 32]),
                state,
                path,
                endpoint,
                ..Default::default()
            };
            let peer = peer(&node);
            assert_eq!((peer.key, peer.link), ([7; 32].into(), link));
            assert_eq!(peer.endpoint.is_some(), link == Link::Direct);
        }
    }

    #[test]
    fn counters_keep_their_direction() {
        let counters = counters([(PublicKey([7; 32]), (1, 2))].into());
        let expected = Bytes {
            received: 1,
            sent: 2,
        };
        assert_eq!(counters, [([7; 32].into(), expected)].into());
    }

    #[test]
    fn one_connected_relay_is_enough() {
        let mut relays = ConnectedRelays::default();
        let mut report = |n, conn_state| {
            let server = server(&relay(n, true), 1);
            relays.update(&Server {
                conn_state,
                ..server
            });
            relays.any()
        };
        assert!(!report(1, RelayState::Connecting));
        assert!(report(1, RelayState::Connected));
        assert!(report(2, RelayState::Connected));
        assert!(report(1, RelayState::Disconnected));
        assert!(!report(2, RelayState::Disconnected));
    }
}

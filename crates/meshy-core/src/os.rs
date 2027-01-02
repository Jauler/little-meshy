//! The boundary to the operating system. Linux and Android implement it differently.

use std::future::Future;
use std::net::Ipv4Addr;

use ipnet::Ipv4Net;
use serde::{Deserialize, Serialize};

use crate::config::{Access, Mesh, DNS_IP, MESH_NET};
use crate::keys::PublicKey;
use crate::transport::Names;
use crate::Cause;

/// Everything the operating system should have set up. Always handed over as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsState {
    /// This node's key. It identifies a tunnel of ours that a crash left behind.
    pub key: PublicKey,
    pub address: Ipv4Addr,
    /// What goes into the tunnel
    pub routes: Vec<Ipv4Net>,
    /// Networks behind other nodes, which go into the tunnel too. Where the system allows
    /// it, what it reaches by itself comes first.
    pub networks: Vec<Ipv4Net>,
    /// Networks that others may reach through this node, and nothing else
    pub gateway_to: Vec<Access>,
    pub mtu: u32,
    /// Nothing while names are off
    pub name_server: Option<NameServer>,
}

/// Who knows the names of devices. The transport answers there, inside the tunnel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameServer {
    pub ip: Ipv4Addr,
    /// What their names end with, without a dot
    pub domain: String,
}

/// What the system makes of the networks behind nodes
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Networks {
    /// What isn't reached through the mesh, as the system has routes of its own
    pub hidden: Vec<Hidden>,
    /// Nothing if others can't reach networks through this node
    pub gateway: Option<Gateway>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hidden {
    /// Behind another node
    pub network: Ipv4Net,
    /// The route of the system. It may be for only a part of the network.
    pub by: Ipv4Net,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gateway {
    /// Those that this node has no route to, except the one to the internet
    pub unknown: Vec<Ipv4Net>,
    /// Why nobody gets through
    pub problem: Option<String>,
}

impl OsState {
    /// The largest packet that fits in a WireGuard packet on a 1500 byte link
    const MTU: u32 = 1420;

    pub fn for_mesh(mesh: &Mesh, names: Option<&Names>) -> Self {
        let networks = mesh.peers.iter().flat_map(|p| &p.networks);
        Self {
            key: mesh.node.key,
            address: mesh.node.ip,
            routes: vec![MESH_NET],
            networks: networks.copied().collect(),
            gateway_to: mesh.gateway_to.clone(),
            mtu: Self::MTU,
            name_server: names.map(|names| NameServer {
                ip: DNS_IP,
                domain: names.domain.clone(),
            }),
        }
    }
}

/// What [`Os::apply`] did
#[derive(Debug, PartialEq, Eq)]
pub enum Applied<T> {
    /// Everything was already as wanted
    Unchanged,
    /// The differences were fixed
    Changed,
    /// The tunnel had to be replaced. The transport has to move to the new one.
    NewTunnel(T),
}

pub trait Os: Send + 'static {
    /// What the transport needs to use the tunnel. Core only passes it on.
    type Tunnel: Send;

    /// Whether the system sends lookups of all names to the [`NameServer`], and not only those
    /// of devices. Then it has to pass on the others.
    const ALL_LOOKUPS: bool;

    /// Prepares a tunnel, after removing one left behind by a crash
    fn open(
        &mut self,
        wanted: &OsState,
    ) -> impl Future<Output = Result<Self::Tunnel, Cause>> + Send;

    /// Compares the system with what is wanted and fixes the differences. Called again
    /// and again, so it must do nothing when they match.
    fn apply(
        &mut self,
        wanted: &OsState,
    ) -> impl Future<Output = Result<Applied<Self::Tunnel>, Cause>> + Send;

    /// Removes everything `open` and `apply` set up
    fn close(&mut self) -> impl Future<Output = ()> + Send;

    /// The kind of tunnel in use, for the status display
    fn describe(&self) -> String;

    /// As of the last `apply`
    fn networks(&self) -> Networks;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{net, network, route, secret};

    #[test]
    fn the_whole_mesh_is_routed_into_the_tunnel() {
        let key = secret(1).public();
        let state = OsState::for_mesh(&network(&[1, 2]).mesh_for(&key).unwrap(), None);
        assert_eq!(state.address, Ipv4Addr::new(100, 64, 1, 1));
        assert_eq!(state.routes, [MESH_NET]);
        assert_eq!(state.key, key);
        assert!(state.networks.is_empty() && state.gateway_to.is_empty());
        assert_eq!(state.name_server, None);
    }

    #[test]
    fn networks_behind_others_and_behind_this_node_are_wanted() {
        let mut network = network(&[1, 2, 3]);
        network.routes = vec![
            route("192.168.1.0/24", 2, None),
            route("10.0.0.0/8", 1, None),
            route("192.168.2.0/24", 3, None),
        ];
        let mesh = network.mesh_for(&secret(1).public()).unwrap();
        let state = OsState::for_mesh(&mesh, None);
        assert_eq!(
            state.networks,
            ["192.168.1.0/24", "192.168.2.0/24"].map(net)
        );
        assert_eq!(state.gateway_to, mesh.gateway_to);
        assert_eq!(state.gateway_to[0].network, net("10.0.0.0/8"));
    }
}

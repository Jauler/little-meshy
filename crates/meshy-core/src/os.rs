//! The boundary to the operating system. Linux and Android implement it differently.

use std::future::Future;
use std::net::Ipv4Addr;

use ipnet::Ipv4Net;

use crate::config::{Mesh, MESH_NET};
use crate::keys::PublicKey;
use crate::Cause;

/// Everything the operating system should have set up. Always handed over as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsState {
    /// This node's key. It identifies a tunnel of ours that a crash left behind.
    pub key: PublicKey,
    pub address: Ipv4Addr,
    /// What goes into the tunnel
    pub routes: Vec<Ipv4Net>,
    pub mtu: u32,
}

impl OsState {
    /// The largest packet that fits in a WireGuard packet on a 1500 byte link
    const MTU: u32 = 1420;

    pub fn for_mesh(mesh: &Mesh) -> Self {
        Self {
            key: mesh.node.key,
            address: mesh.node.ip,
            routes: vec![MESH_NET],
            mtu: Self::MTU,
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{network, secret};

    #[test]
    fn the_whole_mesh_is_routed_into_the_tunnel() {
        let key = secret(1).public();
        let state = OsState::for_mesh(&network(&[1, 2]).mesh_for(&key).unwrap());
        assert_eq!(state.address, Ipv4Addr::new(100, 64, 1, 1));
        assert_eq!(state.routes, [MESH_NET]);
        assert_eq!(state.key, key);
    }
}

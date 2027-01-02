//! The boundary to the network transport, which is libtelio outside of tests.

use std::collections::HashMap;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};

use serde_json::Value;

use crate::config::Mesh;
use crate::keys::{PublicKey, SecretKey};
use crate::status::Link;
use crate::traffic::Bytes;
use crate::Cause;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub key: PublicKey,
    pub link: Link,
    pub endpoint: Option<SocketAddr>,
}

/// What the transport reports about its connections
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Links {
    pub relay_connected: bool,
    /// Peers that aren't listed are offline. The engine decides which are only idle.
    pub peers: Vec<Peer>,
    /// They start over when the transport does, or when a peer comes back
    pub counters: HashMap<PublicKey, Bytes>,
}

/// How devices are found by their names
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Names {
    /// They end with a dot and this. Part of the features, so it can't change while it runs.
    pub domain: String,
    /// Who is asked for all other names
    pub upstream: Vec<Ipv4Addr>,
}

pub trait Transport: Send + 'static {
    /// Same as the [`Os::Tunnel`](crate::os::Os::Tunnel) it's used with
    type Tunnel: Send;

    /// `features` are the transport's own settings. They can't change while it runs.
    fn start(
        &mut self,
        key: &SecretKey,
        features: &Value,
        tunnel: Self::Tunnel,
    ) -> impl Future<Output = Result<(), Cause>> + Send;

    /// Moves a running transport to another tunnel
    fn replace_tunnel(
        &mut self,
        tunnel: Self::Tunnel,
    ) -> impl Future<Output = Result<(), Cause>> + Send;

    /// Replaces the whole mesh configuration. Without `names` it answers no lookups.
    fn apply(
        &mut self,
        mesh: &Mesh,
        names: Option<&Names>,
    ) -> impl Future<Output = Result<(), Cause>> + Send;

    fn links(&mut self) -> impl Future<Output = Result<Links, Cause>> + Send;

    /// The device moved to another network, so connections have to be made again
    fn network_changed(&mut self) -> impl Future<Output = Result<(), Cause>> + Send;

    /// Why a running transport can't work any more, if that's so. Only a new start helps then.
    fn failure(&mut self) -> impl Future<Output = Option<String>> + Send;

    /// Also called after `start` failed
    fn stop(&mut self) -> impl Future<Output = ()> + Send;
}

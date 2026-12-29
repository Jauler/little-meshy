//! Tells members their public addresses, which they need for direct connections through NAT.
//!
//! A member asks from two sockets, so there are two kernel WireGuard interfaces with all
//! members as peers. The answer to a request is where the kernel has that peer. See
//! `doc/stun.md`.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use futures::TryStreamExt;
use meshy_core::config::{Stun, MESH_NET, STUN_IP, STUN_PORT};
use meshy_core::keys::SecretKey;
use meshy_core::Cause;
use rtnetlink::packet_route::link::{InfoKind, LinkAttribute, LinkInfo, LinkMessage};
use rtnetlink::packet_route::route::RouteScope;
use rtnetlink::packet_route::rule::RuleAction;
use rtnetlink::{LinkUnspec, LinkWireguard, RouteMessageBuilder};
use tokio::net::UdpSocket;
use tokio::time::Instant;
use tracing::{debug, info, warn};
use wireguard_uapi::{get, set, DeviceInterface, WgSocket};

use crate::api::Hub;

/// For requests from the WireGuard socket of a member, and from the one it pings with
const INTERFACES: [&str; 2] = ["meshy-stun", "meshy-stun-ping"];

/// WireGuard confirms an answer within 10 s. After 15 s without that, the kernel starts
/// handshakes and keeps a phone awake with them.
const CONFIRMED_AFTER: Duration = Duration::from_secs(12);

/// Nothing changes the peers besides us, this is only for what went wrong before
const REPEAT: Duration = Duration::from_secs(60);

/// From errno.h
const EEXIST: i32 = 17;
const ENODEV: i32 = 19;

/// Before the table with the normal routes
const RULE_PRIORITY: u32 = 100;

/// A member and where its packets may come from
type Members = HashMap<[u8; 32], Ipv4Addr>;

pub struct Server {
    tunnels: [Tunnel; 2],
    confirmed_after: Duration,
}

struct Tunnel {
    name: &'static str,
    socket: UdpSocket,
    /// Members with an answer that isn't confirmed yet: when to look, and what the kernel
    /// had received from them
    answered: HashMap<[u8; 32], (Instant, u64)>,
}

fn context<E: std::fmt::Display>(what: impl std::fmt::Display) -> impl FnOnce(E) -> Cause {
    move |e| format!("{what}: {e}").into()
}

impl Server {
    pub async fn start(key: &SecretKey, stun: &Stun) -> Result<Self, Cause> {
        let (connection, netlink, _) = rtnetlink::new_connection()?;
        tokio::spawn(connection);
        let [first, second] = INTERFACES;
        Ok(Self {
            tunnels: [
                Tunnel::open(&netlink, first, key, stun.port, 10).await?,
                Tunnel::open(&netlink, second, key, stun.ping_port, 20).await?,
            ],
            confirmed_after: CONFIRMED_AFTER,
        })
    }

    pub async fn run(mut self, hub: Arc<Hub>) {
        loop {
            // The whole list each time, so it doesn't matter what was missed
            match hub.members() {
                Ok(members) => {
                    for tunnel in &self.tunnels {
                        if let Err(error) = tunnel.apply_peers(&members) {
                            warn!(name = tunnel.name, %error, "can't update the peers");
                        }
                    }
                }
                Err(error) => warn!(%error, "can't read the members, keeping the peers"),
            }
            let repeat = tokio::time::sleep(REPEAT);
            tokio::pin!(repeat);
            loop {
                tokio::select! {
                    () = hub.members_changed.notified() => break,
                    () = &mut repeat => break,
                    () = self.serve() => {}
                }
            }
        }
    }

    /// Handles one request, or an answer that nobody confirmed. Can be cancelled.
    async fn serve(&mut self) {
        let confirmed_after = self.confirmed_after;
        let [first, second] = &mut self.tunnels;
        let (tunnel, event) = tokio::select! {
            event = first.next() => (first, event),
            event = second.next() => (second, event),
        };
        let name = tunnel.name;
        let result = match event {
            Event::Request(id, from) => tunnel.answer(id, from, confirmed_after).await,
            Event::Unconfirmed(key, received) => tunnel.forget_session(&key, received),
            Event::Error(error) => {
                warn!(name, %error, "can't receive requests");
                // Otherwise a lasting error would keep the processor busy
                tokio::time::sleep(Duration::from_secs(1)).await;
                Ok(())
            }
        };
        if let Err(error) = result {
            warn!(name, %error, "can't answer a request");
        }
    }
}

enum Event {
    Request([u8; 12], SocketAddrV4),
    Unconfirmed([u8; 32], u64),
    Error(io::Error),
}

impl Tunnel {
    async fn open(
        netlink: &rtnetlink::Handle,
        name: &'static str,
        key: &SecretKey,
        port: u16,
        metric: u32,
    ) -> Result<Self, Cause> {
        remove_leftover(netlink, name, key).await?;
        let request = netlink.link().add(LinkWireguard::new(name).build());
        let result = request.execute().await;
        result.map_err(context(format!("can't create the interface {name}")))?;
        let link = find(netlink, name).await?;
        let index = link.ok_or("the new interface is gone")?.header.index;
        // Before it's up. Otherwise members could reach whatever this machine reaches.
        forbid_forwarding(netlink, name).await?;

        let device = set::Device::from_ifname(name)
            .private_key(key.as_bytes())
            .listen_port(port);
        WgSocket::connect()?.set_device(device)?;
        let request = netlink.address().add(index, STUN_IP.into(), 32);
        request.execute().await?;
        let request = netlink
            .link()
            .set(LinkUnspec::new_with_index(index).up().build());
        let result = request.execute().await;
        result.map_err(context(format!("can't use UDP port {port}")))?;
        // Both have the same one. The sockets are bound to an interface, which decides.
        let route = RouteMessageBuilder::<Ipv4Addr>::new()
            .destination_prefix(MESH_NET.addr(), MESH_NET.prefix_len())
            .output_interface(index)
            .scope(RouteScope::Link)
            .priority(metric)
            .build();
        netlink.route().add(route).execute().await?;

        let socket = bind(name)?;
        info!(name, port, "answering STUN");
        Ok(Self {
            name,
            socket,
            answered: HashMap::new(),
        })
    }

    fn device(&self) -> Result<get::Device, Cause> {
        let interface = DeviceInterface::from_name(self.name);
        Ok(WgSocket::connect()?.get_device(interface)?)
    }

    fn set_peers(&self, peers: Vec<set::Peer>) -> Result<(), Cause> {
        let device = set::Device::from_ifname(self.name).peers(peers);
        Ok(WgSocket::connect()?.set_device(device)?)
    }

    /// Adds and removes what differs, so the sessions of others continue
    fn apply_peers(&self, members: &Members) -> Result<(), Cause> {
        let mut missing = members.clone();
        let mut unwanted = Vec::new();
        for peer in self.device()?.peers {
            let ip = mesh_ip(&peer);
            if ip.is_some() && missing.get(&*peer.public_key).copied() == ip {
                missing.remove(&*peer.public_key);
            } else {
                unwanted.push(*peer.public_key);
            }
        }
        if missing.is_empty() && unwanted.is_empty() {
            debug!(
                name = self.name,
                members = members.len(),
                "the peers are right"
            );
            return Ok(());
        }
        let (added, removed) = (missing.len(), unwanted.len());
        debug!(
            name = self.name,
            added, removed, "the peers differ, changing them"
        );
        // First, because an address can only belong to one peer
        self.set_peers(unwanted.iter().map(remove).collect())?;
        let ips: Vec<_> = missing.iter().map(|(k, ip)| (k, IpAddr::V4(*ip))).collect();
        self.set_peers(ips.iter().map(|(k, ip)| add(k, ip)).collect())
    }

    async fn next(&mut self) -> Event {
        let due = self.answered.iter().min_by_key(|(_, (at, _))| *at);
        let due = due.map(|(key, (at, received))| (*key, *at, *received));
        let unconfirmed = async {
            match due {
                Some((key, at, received)) => {
                    tokio::time::sleep_until(at).await;
                    (key, received)
                }
                None => std::future::pending().await,
            }
        };
        let request = async {
            let mut buffer = [0; 1500];
            loop {
                let (length, from) = self.socket.recv_from(&mut buffer).await?;
                let message = buffer.get(..length).unwrap_or_default();
                match (request_id(message), from) {
                    (Some(id), SocketAddr::V4(from)) => return Ok((id, from)),
                    _ => debug!(name = self.name, %from, length, "this isn't a STUN request"),
                }
            }
        };
        tokio::select! {
            (key, received) = unconfirmed => Event::Unconfirmed(key, received),
            result = request => match result {
                Ok((id, from)) => Event::Request(id, from),
                Err(e) => Event::Error(e),
            },
        }
    }

    async fn answer(
        &mut self,
        id: [u8; 12],
        from: SocketAddrV4,
        confirmed_after: Duration,
    ) -> Result<(), Cause> {
        let mut peers = self.device()?.peers.into_iter();
        // The kernel only lets a peer send from its own address
        let Some(peer) = peers.find(|p| mesh_ip(p) == Some(*from.ip())) else {
            debug!(name = self.name, %from, "asked by somebody who was just removed");
            return Ok(());
        };
        let Some(SocketAddr::V4(public)) = peer.endpoint else {
            debug!(name = self.name, %from, endpoint = ?peer.endpoint, "it has no IPv4 address");
            return Ok(());
        };
        self.socket.send_to(&response(id, public), from).await?;
        debug!(name = self.name, %from, %public, "told a member its address");
        let look_at = Instant::now() + confirmed_after;
        self.answered
            .insert(*peer.public_key, (look_at, peer.rx_bytes));
        Ok(())
    }

    /// Members often leave before WireGuard has confirmed the answer. The kernel would then
    /// try to reach them for 90 s. A new peer has no session, so nothing to confirm.
    fn forget_session(&mut self, key: &[u8; 32], received: u64) -> Result<(), Cause> {
        self.answered.remove(key);
        let mut peers = self.device()?.peers.into_iter();
        let Some(peer) = peers.find(|p| *p.public_key == *key) else {
            return Ok(());
        };
        let Some(ip) = mesh_ip(&peer).filter(|_| peer.rx_bytes == received) else {
            debug!(name = self.name, "the answer was confirmed");
            return Ok(());
        };
        debug!(name = self.name, %ip, "the answer wasn't confirmed, forgetting the session");
        self.set_peers(vec![remove(key)])?;
        self.set_peers(vec![add(key, &ip.into())])
    }
}

fn remove(key: &[u8; 32]) -> set::Peer<'_> {
    set::Peer::from_public_key(key).flags(vec![set::WgPeerF::RemoveMe])
}

fn add<'a>(key: &'a [u8; 32], ip: &'a IpAddr) -> set::Peer<'a> {
    let ip = set::AllowedIp {
        ipaddr: ip,
        cidr_mask: Some(32),
    };
    set::Peer::from_public_key(key).allowed_ips(vec![ip])
}

fn mesh_ip(peer: &get::Peer) -> Option<Ipv4Addr> {
    match peer.allowed_ips.as_slice() {
        [ip] if ip.cidr_mask == 32 => match ip.ipaddr {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        },
        _ => None,
    }
}

/// Both interfaces have the same address, so each socket only sees its own
fn bind(name: &str) -> Result<UdpSocket, Cause> {
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None)?;
    socket.bind_device(Some(name.as_bytes()))?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from((STUN_IP, STUN_PORT)).into())?;
    Ok(UdpSocket::from_std(socket.into())?)
}

async fn find(
    netlink: &rtnetlink::Handle,
    name: &str,
) -> Result<Option<LinkMessage>, rtnetlink::Error> {
    let request = netlink.link().get().match_name(name.to_owned());
    match request.execute().try_next().await {
        Err(rtnetlink::Error::NetlinkError(e)) if e.raw_code() == -ENODEV => Ok(None),
        result => result,
    }
}

/// Only needed outside of a container, where interfaces outlive a crash
async fn remove_leftover(
    netlink: &rtnetlink::Handle,
    name: &str,
    key: &SecretKey,
) -> Result<(), Cause> {
    let Some(link) = find(netlink, name).await? else {
        return Ok(());
    };
    let wireguard = link.attributes.iter().any(|a| match a {
        LinkAttribute::LinkInfo(infos) => infos.contains(&LinkInfo::Kind(InfoKind::Wireguard)),
        _ => false,
    });
    let ours = wireguard && {
        let device = WgSocket::connect()?.get_device(DeviceInterface::from_name(name))?;
        // It has no key when we stopped right after creating it
        (device.public_key).is_none_or(|k| *k == *key.public().as_bytes())
    };
    if !ours {
        return Err(format!("the interface {name} exists already and isn't ours").into());
    }
    info!(name, "removing the interface that a crash left behind");
    Ok(netlink.link().del(link.header.index).execute().await?)
}

/// Packets for this machine are found in the local table before this rule applies. All
/// others would be forwarded, if this machine does that, as Docker makes containers do.
async fn forbid_forwarding(netlink: &rtnetlink::Handle, interface: &str) -> Result<(), Cause> {
    let request = netlink.rule().add().v4();
    let request = request.input_interface(interface.to_owned());
    let request = request
        .priority(RULE_PRIORITY)
        .action(RuleAction::Blackhole);
    match request.execute().await {
        // A crash left it
        Err(rtnetlink::Error::NetlinkError(e)) if e.raw_code() == -EEXIST => Ok(()),
        result => result.map_err(context("can't add the rule against forwarding")),
    }
}

/// STUN's fixed number that marks its messages, RFC 5389
const COOKIE: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];
const BINDING_REQUEST: [u8; 2] = [0, 1];

/// `None` if it isn't a request for the sender's address
fn request_id(message: &[u8]) -> Option<[u8; 12]> {
    let (kind, rest) = message.split_first_chunk::<2>()?;
    let (length, rest) = rest.split_first_chunk::<2>()?;
    let (cookie, rest) = rest.split_first_chunk::<4>()?;
    let (id, attributes) = rest.split_first_chunk::<12>()?;
    let complete = attributes.len() == usize::from(u16::from_be_bytes(*length));
    (*kind == BINDING_REQUEST && *cookie == COOKIE && complete).then_some(*id)
}

/// Success, with one attribute: the address, XOR-ed with the cookie
fn response(id: [u8; 12], address: SocketAddrV4) -> Vec<u8> {
    let [a, b, c, d] = COOKIE;
    let port = address.port() ^ u16::from_be_bytes([a, b]);
    let ip = address.ip().to_bits() ^ u32::from_be_bytes([a, b, c, d]);
    let mut message = vec![1, 1, 0, 12];
    message.extend(COOKIE);
    message.extend(id);
    message.extend([0, 0x20, 0, 8, 0, 1]);
    message.extend(port.to_be_bytes());
    message.extend(ip.to_be_bytes());
    message
}

#[cfg(test)]
mod tests;

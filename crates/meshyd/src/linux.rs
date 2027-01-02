//! The Linux side of the tunnel: interface, address, routes and the rule that sends
//! mesh traffic to them. Everything goes through netlink.

mod gateway;
mod resolved;

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::os::fd::BorrowedFd;

use futures::{StreamExt, TryStreamExt};
use ipnet::Ipv4Net;
use nix::net::if_::if_indextoname;
use nix::sys::socket::{setsockopt, sockopt};
use rtnetlink::packet_route::address::AddressAttribute;
use rtnetlink::packet_route::link::{InfoKind, LinkAttribute, LinkFlags, LinkInfo};
use rtnetlink::packet_route::route::{
    RouteAddress, RouteAttribute, RouteMessage, RouteScope, RouteType,
};
use rtnetlink::packet_route::rule::{RuleAction, RuleAttribute, RuleFlags, RuleMessage};
use rtnetlink::packet_route::AddressFamily;
use rtnetlink::{IpVersion, LinkUnspec, LinkWireguard, MulticastGroup, RouteMessageBuilder};
use tracing::{debug, info, trace, warn};

use meshy_client::Outside;
use meshy_core::config::MESH_NET;
use meshy_core::os::{self, Applied, Hidden, Networks, Os, OsState};
use meshy_core::Cause;
use meshy_telio::{Tunnel, FWMARK};

use crate::settings::{Adapter, Settings};
use gateway::{Gateway, Wanted};
use resolved::Resolved;

/// From errno.h
const ENODEV: i32 = 19;
const EOPNOTSUPP: i32 = 95;
/// The kernel's number for the table that everything uses
const MAIN: u32 = 254;

pub struct Linux {
    netlink: rtnetlink::Handle,
    settings: Settings,
    /// Decided when the tunnel is opened
    kernel: bool,
    gateway: Gateway,
    resolved: Resolved,
    /// As of the last `apply`
    networks: Networks,
}

struct Link {
    index: u32,
    kind: Option<InfoKind>,
    up: bool,
    mtu: Option<u32>,
}

fn errno(error: &rtnetlink::Error) -> i32 {
    match error {
        rtnetlink::Error::NetlinkError(message) => -message.raw_code(),
        _ => 0,
    }
}

/// Our rules leave out what has the mark. Lookups don't need help, as only those of devices
/// go into the tunnel.
pub struct Marked;

impl Outside for Marked {
    fn keep_out(&self, socket: BorrowedFd<'_>) {
        if let Err(e) = setsockopt(&socket, sockopt::Mark, &FWMARK) {
            // Mostly it works anyway
            warn!("can't keep a connection out of the tunnel: {e}");
        }
    }
}

/// Adds what was attempted to an error
fn context<E: std::fmt::Display>(what: impl std::fmt::Display) -> impl FnOnce(E) -> Cause {
    move |e| format!("{what}: {e}").into()
}

impl Linux {
    /// `on_change` is called when interfaces, addresses, routes or rules change, no
    /// matter who changed them. Needs a tokio runtime.
    pub fn new(settings: Settings, on_change: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        let (connection, netlink, mut messages) = rtnetlink::new_multicast_connection(&[
            MulticastGroup::Link,
            MulticastGroup::Ipv4Ifaddr,
            MulticastGroup::Ipv4Route,
            MulticastGroup::Ipv4Rule,
        ])?;
        tokio::spawn(connection);
        tokio::spawn(async move {
            while let Some((message, _)) = messages.next().await {
                trace!(?message, "the system's network changed");
                on_change();
            }
            debug!("no more messages from netlink");
        });
        Ok(Self {
            netlink,
            gateway: Gateway::new(&settings.interface),
            resolved: Resolved::new(&settings.interface),
            settings,
            kernel: false,
            networks: Networks::default(),
        })
    }

    fn name(&self) -> &str {
        &self.settings.interface
    }

    fn tunnel(&self) -> Tunnel {
        let name = self.name().to_owned();
        if self.kernel {
            Tunnel::Kernel(name)
        } else {
            Tunnel::Neptun(name)
        }
    }

    async fn link(&self) -> Result<Option<Link>, rtnetlink::Error> {
        let request = self.netlink.link().get().match_name(self.name());
        let message = match request.execute().try_next().await {
            Ok(Some(message)) => message,
            Ok(None) => return Ok(None),
            Err(e) if errno(&e) == ENODEV => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut link = Link {
            index: message.header.index,
            kind: None,
            up: message.header.flags.contains(LinkFlags::Up),
            mtu: None,
        };
        for attribute in message.attributes {
            match attribute {
                LinkAttribute::Mtu(mtu) => link.mtu = Some(mtu),
                LinkAttribute::LinkInfo(infos) => {
                    link.kind = infos.into_iter().find_map(|info| match info {
                        LinkInfo::Kind(kind) => Some(kind),
                        _ => None,
                    });
                }
                _ => {}
            }
        }
        Ok(Some(link))
    }

    async fn delete_link(&self, link: &Link) -> Result<(), rtnetlink::Error> {
        match self.netlink.link().del(link.index).execute().await {
            // Its owner may have been faster
            Err(e) if errno(&e) == ENODEV => Ok(()),
            result => result,
        }
    }

    /// A kernel interface outlives a crash. It's only removed if it has our key.
    async fn remove_leftover(&self, wanted: &OsState) -> Result<(), Cause> {
        let name = self.name();
        let Some(link) = self.link().await? else {
            debug!(name, "no interface was left behind");
            return Ok(());
        };
        let ours = link.kind == Some(InfoKind::Wireguard)
            && interface_key(name)? == Some(*wanted.key.as_bytes());
        debug!(name, kind = ?link.kind, ours, "the interface exists already");
        if !ours {
            return Err(format!(
                "the interface {name} exists already and isn't ours. Remove it, or set \
                 another name in meshyd.toml"
            )
            .into());
        }
        info!(name, "removing the interface that a crash left behind");
        Ok(self.delete_link(&link).await?)
    }

    /// Finds out by creating an interface, which also loads the kernel module
    async fn kernel_has_wireguard(&self) -> Result<bool, Cause> {
        let message = LinkWireguard::new(self.name()).build();
        match self.netlink.link().add(message).execute().await {
            Ok(()) => {}
            Err(e) if errno(&e) == EOPNOTSUPP => return Ok(false),
            Err(e) => return Err(context("can't create a WireGuard interface")(e)),
        }
        if let Some(link) = self.link().await? {
            self.delete_link(&link).await?;
        }
        Ok(true)
    }

    async fn use_kernel(&self) -> Result<bool, Cause> {
        if self.settings.adapter == Adapter::Neptun {
            debug!("neptun was chosen in the settings");
            return Ok(false);
        }
        let available = self.kernel_has_wireguard().await?;
        debug!(available, setting = ?self.settings.adapter, "checked for kernel WireGuard");
        if !available && self.settings.adapter == Adapter::Kernel {
            return Err("the kernel has no WireGuard, but meshyd.toml demands it".into());
        }
        if !available {
            warn!("the kernel has no WireGuard, falling back to neptun, which is slower");
        }
        Ok(available)
    }

    async fn apply_link(&self, link: &Link, wanted: &OsState) -> Result<bool, Cause> {
        if link.up && link.mtu == Some(wanted.mtu) {
            return Ok(false);
        }
        debug!(up = link.up, mtu = ?link.mtu, wanted = wanted.mtu, "interface differs, setting it");
        let message = LinkUnspec::new_with_index(link.index)
            .mtu(wanted.mtu)
            .up()
            .build();
        let result = self.netlink.link().set(message).execute().await;
        result.map_err(context("can't bring the interface up"))?;
        Ok(true)
    }

    async fn apply_address(&self, link: &Link, wanted: &OsState) -> Result<bool, Cause> {
        let request = self.netlink.address().get();
        let request = request.set_link_index_filter(link.index);
        let addresses: Vec<_> = request.execute().try_collect().await?;
        let (mut present, mut changed) = (false, false);
        for address in addresses {
            let ip = address.attributes.iter().find_map(|a| match a {
                AddressAttribute::Local(IpAddr::V4(ip)) => Some(*ip),
                _ => None,
            });
            let Some(ip) = ip else {
                continue;
            };
            if ip == wanted.address && address.header.prefix_len == 32 {
                present = true;
                continue;
            }
            debug!(%ip, wanted = %wanted.address, "address isn't wanted, removing it");
            let result = self.netlink.address().del(address).execute().await;
            result.map_err(context(format!("can't remove the address {ip}")))?;
            changed = true;
        }
        if !present {
            let ip = wanted.address;
            debug!(%ip, "address is missing, adding it");
            let request = self.netlink.address().add(link.index, ip.into(), 32);
            let result = request.execute().await;
            result.map_err(context(format!("can't add the address {ip}")))?;
        }
        Ok(changed || !present)
    }

    async fn routes(&self) -> Result<Vec<RouteMessage>, rtnetlink::Error> {
        let filter = RouteMessageBuilder::<Ipv4Addr>::new().build();
        let routes = self.netlink.route().get(filter).execute();
        routes.try_collect().await
    }

    async fn apply_routes(
        &self,
        link: &Link,
        routes: &[RouteMessage],
        wanted: &OsState,
    ) -> Result<bool, Cause> {
        let tables = [self.settings.table, self.settings.networks_table()];
        let wanted = [&wanted.routes, &wanted.networks];
        let wanted = tables.into_iter().zip(wanted);
        let mut missing: BTreeSet<(u32, Ipv4Net)> = wanted
            .flat_map(|(table, routes)| routes.iter().map(move |r| (table, *r)))
            .collect();
        let mut changed = false;
        // Only routes to our interface are ours, even inside our tables
        for route in routes {
            let table = route_table(route);
            if !tables.contains(&table) || !route_interfaces(route).contains(&link.index) {
                continue;
            }
            let destination = route_destination(route);
            if destination.is_some_and(|d| missing.remove(&(table, d))) {
                continue;
            }
            debug!(?destination, table, "route isn't wanted, removing it");
            let result = self.netlink.route().del(route.clone()).execute().await;
            result.map_err(context(format!("can't remove the route {destination:?}")))?;
            changed = true;
        }
        for (table, route) in missing {
            debug!(%route, table, "route is missing, adding it");
            let message = RouteMessageBuilder::<Ipv4Addr>::new()
                .destination_prefix(route.addr(), route.prefix_len())
                .output_interface(link.index)
                .scope(RouteScope::Link)
                .table_id(table)
                .build();
            let result = self.netlink.route().add(message).execute().await;
            result.map_err(context(format!("can't add the route {route}")))?;
            changed = true;
        }
        Ok(changed)
    }

    /// In this order:
    ///
    /// 1. Everything is looked up in our table, except libtelio's own packets, which would
    ///    otherwise go around in circles.
    /// 2. For networks behind other nodes, the system's own routes come first, but not the one
    ///    to the internet. Only for these networks, or it would change the order for everything
    ///    else on this machine.
    /// 3. What is left of these networks goes to the other nodes.
    fn rules(&self, networks: &[Ipv4Net]) -> Vec<Rule> {
        let settings = &self.settings;
        let first = settings.rule_priority;
        let unmarked = |table, priority| Rule {
            unmarked: true,
            to: None,
            attributes: vec![
                RuleAttribute::FwMark(FWMARK),
                RuleAttribute::Table(table),
                RuleAttribute::Priority(priority),
            ],
        };
        let own_first = |network: &Ipv4Net| Rule {
            unmarked: false,
            to: Some(*network),
            attributes: vec![
                RuleAttribute::Table(MAIN),
                RuleAttribute::SuppressPrefixLen(0),
                RuleAttribute::Priority(first + 1),
            ],
        };
        let mut rules = vec![unmarked(settings.table, first)];
        if !networks.is_empty() {
            rules.extend(networks.iter().map(own_first));
            rules.push(unmarked(settings.networks_table(), first + 2));
        }
        rules
    }

    async fn apply_rules(&self, wanted: &[Rule]) -> Result<bool, Cause> {
        let mut missing = wanted.to_vec();
        let mut changed = false;
        let rules = self.netlink.rule().get(IpVersion::V4).execute();
        for rule in rules.try_collect::<Vec<_>>().await? {
            let of_ours = |r: &Rule| r.matches(&rule);
            if let Some(found) = missing.iter().position(of_ours) {
                missing.swap_remove(found);
                continue;
            }
            // One that we would make for the network it's about, but don't want or have twice
            let network: Vec<_> = rule_destination(&rule).into_iter().collect();
            let networks = if network.is_empty() {
                &[MESH_NET][..]
            } else {
                &network
            };
            if !self.rules(networks).iter().any(of_ours) {
                continue;
            }
            debug!(?rule, "the rule isn't wanted, removing it");
            let result = self.netlink.rule().del(rule).execute().await;
            result.map_err(context("can't remove a routing rule"))?;
            changed = true;
        }
        for rule in missing {
            debug!(?rule, "the rule is missing, adding it");
            let request = self.netlink.rule().add().v4().action(RuleAction::ToTable);
            let mut request = match rule.to {
                Some(network) => request.destination_prefix(network.addr(), network.prefix_len()),
                None => request,
            };
            let message = request.message_mut();
            if rule.unmarked {
                message.header.flags |= RuleFlags::Invert;
            }
            message.attributes.extend(rule.attributes);
            let result = request.execute().await;
            result.map_err(context("can't add a routing rule"))?;
            changed = true;
        }
        Ok(changed)
    }

    async fn apply_gateway(
        &mut self,
        own_routes: &[RouteMessage],
        wanted: &OsState,
    ) -> Result<bool, Cause> {
        let access = &wanted.gateway_to;
        let leading = access
            .iter()
            .flat_map(|a| leading_to(own_routes, a.network));
        let names = leading.filter_map(|index| if_indextoname(index).ok());
        let interfaces = names.filter_map(|n| n.into_string().ok()).collect();
        self.gateway.apply(Wanted { access, interfaces }).await
    }

    async fn remove_all(&mut self) -> Result<(), Cause> {
        // What is left in the firewall doesn't keep the rest from being removed
        if let Err(error) = self.gateway.remove().await {
            warn!(%error, "can't remove the firewall rules");
        }
        self.apply_rules(&[]).await?;
        // Address and routes disappear with the interface, and that with libtelio
        if let Some(link) = self.link().await? {
            debug!("the interface is still there, removing it");
            self.delete_link(&link).await?;
        }
        Ok(())
    }
}

/// A routing rule of ours
#[derive(Debug, Clone)]
struct Rule {
    /// Skipped by libtelio's own packets
    unmarked: bool,
    to: Option<Ipv4Net>,
    attributes: Vec<RuleAttribute>,
}

impl Rule {
    fn matches(&self, found: &RuleMessage) -> bool {
        found.header.flags.contains(RuleFlags::Invert) == self.unmarked
            && rule_destination(found) == self.to
            && self.attributes.iter().all(|a| found.attributes.contains(a))
    }
}

fn rule_destination(rule: &RuleMessage) -> Option<Ipv4Net> {
    let ip = rule.attributes.iter().find_map(|a| match a {
        RuleAttribute::Destination(IpAddr::V4(ip)) => Some(*ip),
        _ => None,
    });
    Ipv4Net::new(ip?, rule.header.dst_len).ok()
}

/// The public key of a kernel WireGuard interface
fn interface_key(name: &str) -> Result<Option<[u8; 32]>, Cause> {
    let error = "can't read the key of the existing interface";
    let mut socket = wireguard_uapi::WgSocket::connect().map_err(context(error))?;
    let interface = wireguard_uapi::DeviceInterface::from_name(name);
    let device = socket.get_device(interface).map_err(context(error))?;
    Ok(device.public_key.map(|key| *key))
}

fn route_table(route: &RouteMessage) -> u32 {
    let table = route.attributes.iter().find_map(|a| match a {
        RouteAttribute::Table(table) => Some(*table),
        _ => None,
    });
    table.unwrap_or(route.header.table.into())
}

/// More than one if the traffic is spread
fn route_interfaces(route: &RouteMessage) -> Vec<u32> {
    let of_attribute = |a: &RouteAttribute| match a {
        RouteAttribute::Oif(index) => vec![*index],
        RouteAttribute::MultiPath(hops) => hops.iter().map(|h| h.interface_index).collect(),
        _ => vec![],
    };
    route.attributes.iter().flat_map(of_attribute).collect()
}

/// Whether it's one of the system, by which it reaches others
fn is_own(route: &RouteMessage, tunnel: &Link) -> bool {
    route_table(route) == MAIN
        && route.header.kind == RouteType::Unicast
        && !route_interfaces(route).contains(&tunnel.index)
}

/// The interfaces to a network and to its parts. If nothing else is known, that's the way to
/// the internet.
fn leading_to(routes: &[RouteMessage], network: Ipv4Net) -> Vec<u32> {
    let with_destination = routes
        .iter()
        .filter_map(|r| Some((route_destination(r)?, r)));
    let around = with_destination
        .clone()
        .filter(|(d, _)| d.contains(&network));
    let best = around.map(|(d, _)| d.prefix_len()).max();
    let leading = with_destination.filter(|(d, _)| {
        network.contains(d) || (d.contains(&network) && Some(d.prefix_len()) == best)
    });
    leading.flat_map(|(_, r)| route_interfaces(r)).collect()
}

/// Where the system's own routes take over from those to other nodes
fn hidden(networks: &[Ipv4Net], own: &[Ipv4Net]) -> Vec<Hidden> {
    let by_own = |network: &Ipv4Net| {
        let around = own.iter().filter(|r| r.contains(network));
        let by = match around.max_by_key(|r| r.prefix_len()) {
            Some(route) => vec![*route],
            None => own
                .iter()
                .filter(|r| network.contains(*r))
                .copied()
                .collect(),
        };
        let network = *network;
        by.into_iter().map(move |by| Hidden { network, by })
    };
    networks.iter().flat_map(by_own).collect()
}

fn route_destination(route: &RouteMessage) -> Option<Ipv4Net> {
    let ip = route.attributes.iter().find_map(|a| match a {
        RouteAttribute::Destination(RouteAddress::Inet(ip)) => Some(*ip),
        _ => None,
    });
    // The default route has no destination
    let ip = ip.unwrap_or(Ipv4Addr::UNSPECIFIED);
    let is_v4 = route.header.address_family == AddressFamily::Inet;
    is_v4
        .then(|| Ipv4Net::new(ip, route.header.destination_prefix_length).ok())
        .flatten()
}

impl Os for Linux {
    type Tunnel = Tunnel;
    /// systemd-resolved only sends those of devices
    const ALL_LOOKUPS: bool = false;

    async fn open(&mut self, wanted: &OsState) -> Result<Tunnel, Cause> {
        self.remove_leftover(wanted).await?;
        self.kernel = self.use_kernel().await?;
        Ok(self.tunnel())
    }

    async fn apply(&mut self, wanted: &OsState) -> Result<Applied<Tunnel>, Cause> {
        let Some(link) = self.link().await? else {
            warn!(
                name = self.name(),
                "the interface was removed by something else"
            );
            return Ok(Applied::NewTunnel(self.tunnel()));
        };
        let mut changed = self.apply_link(&link, wanted).await?;
        changed |= self.apply_address(&link, wanted).await?;
        let routes = self.routes().await?;
        changed |= self.apply_routes(&link, &routes, wanted).await?;
        changed |= self.apply_rules(&self.rules(&wanted.networks)).await?;

        let own: Vec<_> = routes.into_iter().filter(|r| is_own(r, &link)).collect();
        let known = own.iter().filter_map(route_destination);
        let known: Vec<_> = known.filter(|d| d.prefix_len() > 0).collect();
        self.networks.hidden = hidden(&wanted.networks, &known);
        let result = self.apply_gateway(&own, wanted).await;
        self.networks.gateway = Some(os::Gateway {
            unknown: gateway::unknown(&wanted.gateway_to, &known),
            problem: result.as_ref().err().map(ToString::to_string),
        });
        let names = self.resolved.apply(link.index, wanted.name_server.as_ref());
        let names = names
            .await
            .map_err(context("devices can't be found by name"));
        // Both were tried before one of them may fail
        changed |= result.map_err(context("others can't reach networks through this machine"))?;
        changed |= names?;
        Ok(if changed {
            Applied::Changed
        } else {
            Applied::Unchanged
        })
    }

    async fn close(&mut self) {
        if let Err(error) = self.remove_all().await {
            warn!(%error, "can't remove everything from the system");
        }
    }

    fn describe(&self) -> String {
        let kind = if self.kernel {
            "kernel WireGuard"
        } else {
            "neptun"
        };
        kind.into()
    }

    fn networks(&self) -> Networks {
        self.networks.clone()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::fd::AsFd;
    use std::process::Command;
    use std::sync::Arc;
    use std::time::Duration;

    use meshy_core::config::Access;

    use super::*;

    const KEY: &str = "dwdtCnMYpX08FsFyUbJmRd9ML4frwJkqsXf7pR25LCo=";

    /// Gives the test's thread, and commands it runs, an empty network of their own
    pub(super) fn isolate() {
        nix::sched::unshare(nix::sched::CloneFlags::CLONE_NEWNET)
            .expect("these tests need their own namespace, run them with ./dev test");
    }

    pub(super) fn ip(arguments: &str) -> String {
        let mut command = Command::new("ip");
        let output = command.args(arguments.split(' ')).output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "ip {arguments}: {error}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn wanted() -> OsState {
        OsState {
            key: KEY.parse::<meshy_core::keys::SecretKey>().unwrap().public(),
            address: Ipv4Addr::new(100, 64, 1, 1),
            routes: vec![meshy_core::config::MESH_NET],
            networks: vec![],
            gateway_to: vec![],
            mtu: 1420,
            name_server: None,
        }
    }

    fn net(text: &str) -> Ipv4Net {
        text.parse().unwrap()
    }

    fn with_networks(networks: &[&str]) -> OsState {
        OsState {
            networks: networks.iter().map(|n| net(n)).collect(),
            ..wanted()
        }
    }

    fn linux() -> Linux {
        Linux::new(Settings::default(), || {}).unwrap()
    }

    /// Opened, with the interface libtelio would have created, and applied
    async fn applied() -> Linux {
        isolate();
        let mut linux = linux();
        linux.open(&wanted()).await.unwrap();
        ip("link add meshy0 type wireguard");
        let applied = linux.apply(&wanted()).await.unwrap();
        assert!(matches!(applied, Applied::Changed));
        linux
    }

    #[tokio::test]
    async fn kernel_wireguard_is_preferred() {
        isolate();
        let mut linux = linux();
        let tunnel = linux.open(&wanted()).await.unwrap();
        assert!(matches!(tunnel, Tunnel::Kernel(name) if name == "meshy0"));
        assert_eq!(linux.describe(), "kernel WireGuard");
        assert!(!ip("link").contains("meshy0"), "the test interface is gone");
    }

    #[tokio::test]
    async fn neptun_can_be_chosen() {
        isolate();
        let mut linux = linux();
        linux.settings.adapter = Adapter::Neptun;
        let tunnel = linux.open(&wanted()).await.unwrap();
        assert!(matches!(tunnel, Tunnel::Neptun(_)));
        assert_eq!(linux.describe(), "neptun");
    }

    #[tokio::test]
    async fn mesh_traffic_goes_into_the_tunnel_except_our_own_packets() {
        let mut linux = applied().await;
        let route = ip("route get 100.64.1.2");
        assert!(route.contains("dev meshy0"), "{route}");
        assert!(route.contains("src 100.64.1.1"), "{route}");
        let marked = Command::new("ip")
            .args(["route", "get", "100.64.1.2", "mark", &FWMARK.to_string()])
            .output()
            .unwrap();
        assert!(!marked.status.success(), "marked packets skip our table");

        let ours = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        assert!(ours.connect("100.64.1.2:80").is_ok());
        Marked.keep_out(ours.as_fd());
        assert!(ours.connect("100.64.1.2:80").is_err());

        let again = linux.apply(&wanted()).await.unwrap();
        assert!(matches!(again, Applied::Unchanged));
    }

    #[tokio::test]
    async fn every_outside_change_is_repaired() {
        let mut linux = applied().await;
        let state = || {
            let link = ip("-o link show meshy0");
            let address = ip("-o -4 addr show meshy0");
            let routes = ip("route show table 1000");
            [link, address, routes, ip("rule")]
        };
        let good = state();
        for change in [
            "route del 100.64.0.0/10 table 1000",
            "route add 10.9.0.0/16 dev meshy0 table 1000",
            "route add default dev meshy0 table 1000",
            "addr del 100.64.1.1/32 dev meshy0",
            "addr add 10.1.1.1/24 dev meshy0",
            "addr flush dev meshy0",
            "rule del priority 100",
            "link set meshy0 down",
            "link set meshy0 mtu 1300",
        ] {
            ip(change);
            let applied = linux.apply(&wanted()).await.unwrap();
            assert!(matches!(applied, Applied::Changed), "{change}");
            assert_eq!(state(), good, "{change}");
            let applied = linux.apply(&wanted()).await.unwrap();
            assert!(matches!(applied, Applied::Unchanged), "{change}");
        }
    }

    #[tokio::test]
    async fn what_the_system_reaches_by_itself_wins_over_networks_behind_nodes() {
        let mut linux = applied().await;
        ip("link add lan0 type dummy");
        ip("link set lan0 up");
        ip("addr add 192.168.1.5/24 dev lan0");
        ip("route add default via 192.168.1.1");
        ip("route add 10.1.2.0/24 via 192.168.1.2");
        let before = ip("rule");
        let networks = [
            "192.168.1.0/24",
            "192.168.1.128/25",
            "10.0.0.0/8",
            "10.1.0.0/16",
        ];
        let wanted = with_networks(&networks);
        let applied = linux.apply(&wanted).await.unwrap();
        assert!(matches!(applied, Applied::Changed));
        for (to, expected) in [
            ("10.9.9.9", "dev meshy0"),
            ("10.1.1.1", "dev meshy0"),
            // Of the system, also when an entry is more specific
            ("10.1.2.3", "via 192.168.1.2"),
            ("192.168.1.200", "dev lan0"),
            // Not about any of the networks
            ("192.168.2.1", "via 192.168.1.1"),
            ("100.64.1.2", "dev meshy0"),
        ] {
            let route = ip(&format!("route get {to}"));
            assert!(route.contains(expected), "{route}");
            let route = ip(&format!("route get {to} mark {FWMARK}"));
            assert!(!route.contains("meshy0"), "for libtelio: {route}");
        }
        let hidden = |network: &str, by: &str| Hidden {
            network: net(network),
            by: net(by),
        };
        let expected = [
            hidden("192.168.1.0/24", "192.168.1.0/24"),
            hidden("192.168.1.128/25", "192.168.1.0/24"),
            hidden("10.0.0.0/8", "10.1.2.0/24"),
            hidden("10.1.0.0/16", "10.1.2.0/24"),
        ];
        assert_eq!(linux.networks().hidden, expected);

        // Away from that network
        ip("addr flush dev lan0");
        linux.apply(&wanted).await.unwrap();
        assert!(ip("route get 192.168.1.200").contains("dev meshy0"));
        assert!(linux.networks().hidden.is_empty());

        linux.apply(&super::tests::wanted()).await.unwrap();
        assert_eq!(ip("rule"), before);
        assert!(!ip("route show table all").contains("table 1001"));
    }

    #[tokio::test]
    async fn changed_networks_are_repaired() {
        let mut linux = applied().await;
        let wanted = with_networks(&["192.168.1.0/24", "10.0.0.0/8"]);
        linux.apply(&wanted).await.unwrap();
        // In no particular order
        let state = || {
            let all = [ip("rule"), ip("route show table 1001")].concat();
            all.lines().map(str::to_owned).collect::<BTreeSet<_>>()
        };
        let good = state();
        assert_eq!(good.len(), 3 + 1 + 2 + 1 + 2, "{good:?}");
        for change in [
            "route del 10.0.0.0/8 table 1001",
            "route add 10.9.0.0/16 dev meshy0 table 1001",
            "rule del priority 101",
            "rule del priority 102",
            "rule add priority 101 to 10.9.0.0/16 lookup main suppress_prefixlength 0",
        ] {
            ip(change);
            let applied = linux.apply(&wanted).await.unwrap();
            assert!(matches!(applied, Applied::Changed), "{change}");
            assert_eq!(state(), good, "{change}");
            let applied = linux.apply(&wanted).await.unwrap();
            assert!(matches!(applied, Applied::Unchanged), "{change}");
        }
        ip("rule add priority 101 from 10.7.0.0/16 lookup 77");
        assert!(matches!(
            linux.apply(&wanted).await.unwrap(),
            Applied::Unchanged
        ));
        linux.close().await;
        let rules = ip("rule");
        assert!(rules.contains("lookup 77"));
        assert!(
            !rules.contains("suppress_prefixlength") && !rules.contains("100"),
            "{rules}"
        );
    }

    #[tokio::test]
    async fn a_gateway_forwards_to_the_interfaces_of_its_networks() {
        let mut linux = applied().await;
        for (name, address) in [("lan0", "192.168.1.5/24"), ("lan1", "10.5.0.1/16")] {
            ip(&format!("link add {name} type dummy"));
            ip(&format!("link set {name} up"));
            ip(&format!("addr add {address} dev {name}"));
        }
        let gateway_to = ["10.0.0.0/8", "172.16.0.0/16"].map(|network| Access {
            network: net(network),
            from: vec![Ipv4Addr::new(100, 64, 1, 2)],
        });
        let forwards = |name: &str| {
            let path = format!("/proc/sys/net/ipv4/conf/{name}/forwarding");
            std::fs::read_to_string(path).unwrap().trim() == "1"
        };
        // A new network gets it from the first one
        std::fs::write("/proc/sys/net/ipv4/ip_forward", "0").unwrap();
        let wanted = OsState {
            gateway_to: gateway_to.into(),
            ..wanted()
        };
        linux.apply(&wanted).await.unwrap();
        assert_eq!(
            ["lan0", "lan1", "meshy0"].map(forwards),
            [false, true, true]
        );
        let gateway = linux.networks().gateway.unwrap();
        assert_eq!(gateway.unknown, [net("172.16.0.0/16")]);
        assert_eq!(gateway.problem, None);

        // The way to the internet is better than none
        ip("route add default via 192.168.1.1");
        linux.apply(&wanted).await.unwrap();
        assert_eq!(["lan0", "lan1"].map(forwards), [true, true]);
        assert_eq!(linux.networks().gateway.unwrap().unknown.len(), 1);
        let again = linux.apply(&wanted).await.unwrap();
        assert!(matches!(again, Applied::Unchanged));
        linux.close().await;
        assert_eq!(["lan0", "lan1"].map(forwards), [false, false]);
    }

    #[tokio::test]
    async fn a_new_address_replaces_the_old_one() {
        let mut linux = applied().await;
        let mut wanted = wanted();
        wanted.address = Ipv4Addr::new(100, 64, 1, 9);
        linux.apply(&wanted).await.unwrap();
        let addresses = ip("-o -4 addr show meshy0");
        assert!(addresses.contains("100.64.1.9/32"), "{addresses}");
        assert!(!addresses.contains("100.64.1.1/32"), "{addresses}");
    }

    #[tokio::test]
    async fn other_routes_and_rules_are_left_alone() {
        let mut linux = applied().await;
        ip("link add other type dummy");
        ip("link set other up");
        ip("route add 10.8.0.0/16 dev other table 1000");
        ip("rule add priority 100 from 10.7.0.0/16 lookup 77");
        let applied = linux.apply(&wanted()).await.unwrap();
        assert!(matches!(applied, Applied::Unchanged));
        linux.close().await;
        assert!(ip("route show table 1000").contains("10.8.0.0/16"));
        assert!(ip("rule").contains("lookup 77"));
        assert!(!ip("rule").contains("lookup 1000"));
        assert!(!ip("link").contains("meshy0"));
    }

    #[tokio::test]
    async fn a_removed_interface_needs_a_new_tunnel() {
        let mut linux = applied().await;
        ip("link del meshy0");
        let applied = linux.apply(&wanted()).await.unwrap();
        assert!(matches!(applied, Applied::NewTunnel(Tunnel::Kernel(_))));
    }

    /// An interface with this key, as a crash would leave it
    fn leftover(key: [u8; 32]) {
        ip("link add meshy0 type wireguard");
        let device = wireguard_uapi::set::Device::from_ifname("meshy0").private_key(&key);
        let mut socket = wireguard_uapi::WgSocket::connect().unwrap();
        socket.set_device(device).unwrap();
    }

    #[tokio::test]
    async fn our_own_leftover_is_removed() {
        isolate();
        let key: meshy_core::keys::SecretKey = KEY.parse().unwrap();
        leftover(*key.as_bytes());
        linux().open(&wanted()).await.unwrap();
        assert!(!ip("link").contains("meshy0"));
    }

    #[tokio::test]
    async fn interfaces_of_others_are_not_touched() {
        isolate();
        leftover([1; 32]);
        let error = linux().open(&wanted()).await.unwrap_err();
        assert!(error.to_string().contains("isn't ours"), "{error}");
        ip("link del meshy0");
        ip("link add meshy0 type dummy");
        assert!(linux().open(&wanted()).await.is_err());
        assert!(ip("link").contains("meshy0"));
    }

    #[tokio::test]
    async fn changes_are_reported() {
        isolate();
        let changed = Arc::new(tokio::sync::Notify::new());
        let notify = changed.clone();
        let _linux = Linux::new(Settings::default(), move || notify.notify_one()).unwrap();
        ip("link set lo up");
        for change in [
            "link add x type dummy",
            "addr add 10.1.1.1/24 dev x",
            "route add 10.2.0.0/16 dev lo",
            "rule add priority 9 lookup 9",
        ] {
            // Whatever the last change caused has to be over
            while tokio::time::timeout(Duration::from_millis(50), changed.notified())
                .await
                .is_ok()
            {}
            ip(change);
            let reported = tokio::time::timeout(Duration::from_secs(1), changed.notified());
            reported.await.expect(change);
        }
    }
}

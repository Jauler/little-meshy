//! The Linux side of the tunnel: interface, address, routes and the rule that sends
//! mesh traffic to them. Everything goes through netlink.

use std::net::{IpAddr, Ipv4Addr};

use futures::{StreamExt, TryStreamExt};
use ipnet::Ipv4Net;
use rtnetlink::packet_route::address::AddressAttribute;
use rtnetlink::packet_route::link::{InfoKind, LinkAttribute, LinkFlags, LinkInfo};
use rtnetlink::packet_route::route::{RouteAddress, RouteAttribute, RouteMessage, RouteScope};
use rtnetlink::packet_route::rule::{RuleAction, RuleAttribute, RuleFlags, RuleMessage};
use rtnetlink::packet_route::AddressFamily;
use rtnetlink::{IpVersion, LinkUnspec, LinkWireguard, MulticastGroup, RouteMessageBuilder};
use tracing::{debug, info, trace, warn};

use meshy_core::os::{Applied, Os, OsState};
use meshy_core::Cause;
use meshy_telio::{Tunnel, FWMARK};

use crate::settings::{Adapter, Settings};

/// From errno.h
const ENODEV: i32 = 19;
const EOPNOTSUPP: i32 = 95;

pub struct Linux {
    netlink: rtnetlink::Handle,
    settings: Settings,
    /// Decided when the tunnel is opened
    kernel: bool,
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
            settings,
            kernel: false,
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

    async fn apply_routes(&self, link: &Link, wanted: &OsState) -> Result<bool, Cause> {
        let table = self.settings.table;
        let filter = RouteMessageBuilder::<Ipv4Addr>::new().build();
        let routes: Vec<_> = self
            .netlink
            .route()
            .get(filter)
            .execute()
            .try_collect()
            .await?;
        let mut missing = wanted.routes.clone();
        let mut changed = false;
        // Only routes to our interface are ours, even inside our table
        for route in routes {
            if route_table(&route) != table || route_interface(&route) != Some(link.index) {
                continue;
            }
            let destination = route_destination(&route);
            if let Some(found) = missing.iter().position(|r| Some(*r) == destination) {
                missing.swap_remove(found);
                continue;
            }
            debug!(?destination, table, "route isn't wanted, removing it");
            let result = self.netlink.route().del(route).execute().await;
            result.map_err(context(format!("can't remove the route {destination:?}")))?;
            changed = true;
        }
        for route in missing {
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

    /// The rule sends everything to our table except libtelio's own packets, which would
    /// otherwise go around in circles.
    async fn find_rule(&self) -> Result<Option<RuleMessage>, rtnetlink::Error> {
        let mut rules = self.netlink.rule().get(IpVersion::V4).execute();
        while let Some(rule) = rules.try_next().await? {
            let has = |wanted| rule.attributes.contains(&wanted);
            if rule.header.flags.contains(RuleFlags::Invert)
                && has(RuleAttribute::FwMark(FWMARK))
                && has(RuleAttribute::Table(self.settings.table))
                && has(RuleAttribute::Priority(self.settings.rule_priority))
            {
                return Ok(Some(rule));
            }
        }
        Ok(None)
    }

    async fn apply_rule(&self) -> Result<bool, Cause> {
        if self.find_rule().await?.is_some() {
            return Ok(false);
        }
        let (table, priority) = (self.settings.table, self.settings.rule_priority);
        debug!(table, priority, "the rule is missing, adding it");
        let request = self.netlink.rule().add().v4();
        let mut request = request
            .fw_mark(FWMARK)
            .table_id(table)
            .priority(priority)
            .action(RuleAction::ToTable);
        request.message_mut().header.flags |= RuleFlags::Invert;
        let result = request.execute().await;
        result.map_err(context("can't add the routing rule"))?;
        Ok(true)
    }

    async fn remove_all(&self) -> Result<(), rtnetlink::Error> {
        if let Some(rule) = self.find_rule().await? {
            debug!("removing the rule");
            self.netlink.rule().del(rule).execute().await?;
        }
        // Address and routes disappear with the interface, and that with libtelio
        if let Some(link) = self.link().await? {
            debug!("the interface is still there, removing it");
            self.delete_link(&link).await?;
        }
        Ok(())
    }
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

fn route_interface(route: &RouteMessage) -> Option<u32> {
    route.attributes.iter().find_map(|a| match a {
        RouteAttribute::Oif(index) => Some(*index),
        _ => None,
    })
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
        changed |= self.apply_routes(&link, wanted).await?;
        changed |= self.apply_rule().await?;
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
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;

    const KEY: &str = "dwdtCnMYpX08FsFyUbJmRd9ML4frwJkqsXf7pR25LCo=";

    /// Gives the test's thread, and commands it runs, an empty network of their own
    fn isolate() {
        nix::sched::unshare(nix::sched::CloneFlags::CLONE_NEWNET)
            .expect("these tests need their own namespace, run them with ./dev test");
    }

    fn ip(arguments: &str) -> String {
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
            mtu: 1420,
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

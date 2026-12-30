//! Networks behind devices, and who may use them.

use std::net::Ipv4Addr;

use ipnet::Ipv4Net;
use meshy_core::config::{private, Route};
use meshy_core::keys::PublicKey;
use rusqlite::{params, Connection, OptionalExtension};

use super::{member, parsed, Refused, Store};

/// Stays the same when the route changes, and isn't used again
pub type RouteId = i64;

/// What people write: a network, or a single address
pub fn parse_network(text: &str) -> Result<Ipv4Net, Refused> {
    let text = text.trim();
    let address = || text.parse::<Ipv4Addr>().map(Ipv4Net::from);
    let network = text.parse().or_else(|_| address());
    network.map_err(|_| {
        let help = "write a network like 192.168.50.0/24, or a single IPv4 address";
        Refused::BadRoute(help.into())
    })
}

impl Store {
    /// In the order they were added
    pub fn routes(&self) -> Result<Vec<(RouteId, Route)>, Refused> {
        Ok(routes(&self.db)?)
    }

    pub fn add_route(&mut self, route: Route) -> Result<(RouteId, Route), Refused> {
        self.change(|db| {
            let route = checked(db, None, route)?;
            db.execute(
                "INSERT INTO routes (network, gateway, for_all)
                 VALUES (?1, (SELECT id FROM members WHERE key = ?2), ?3)",
                values(&route),
            )?;
            let id = db.last_insert_rowid();
            set_devices(db, id, &route)?;
            Ok((id, route))
        })
    }

    pub fn change_route(&mut self, id: RouteId, route: Route) -> Result<Route, Refused> {
        self.change(|db| {
            let route = checked(db, Some(id), route)?;
            let (network, gateway, for_all) = values(&route);
            let changed = db.execute(
                "UPDATE routes SET network = ?1, for_all = ?3,
                     gateway = (SELECT id FROM members WHERE key = ?2) WHERE id = ?4",
                params![network, gateway, for_all, id],
            )?;
            if changed == 0 {
                return Err(Refused::NoRoute);
            }
            db.execute("DELETE FROM route_devices WHERE route = ?1", [id])?;
            set_devices(db, id, &route)?;
            Ok(route)
        })
    }

    pub fn remove_route(&mut self, id: RouteId) -> Result<Route, Refused> {
        self.change(|db| {
            let mut all = routes(db)?.into_iter();
            let (_, route) = all.find(|(i, _)| *i == id).ok_or(Refused::NoRoute)?;
            db.execute("DELETE FROM routes WHERE id = ?1", [id])?;
            Ok(route)
        })
    }

    pub fn can_route(&self, key: &PublicKey) -> Result<bool, Refused> {
        Ok(can_route(&self.db, key)?)
    }

    /// Saved, so that it's known while the device is off
    pub fn set_can_route(&mut self, key: &PublicKey, can: bool) -> Result<(), Refused> {
        if self.can_route(key)? != can {
            let set = "UPDATE members SET can_route = ?2 WHERE key = ?1";
            self.db.execute(set, params![key.to_string(), can])?;
        }
        Ok(())
    }
}

fn can_route(db: &Connection, key: &PublicKey) -> rusqlite::Result<bool> {
    let query = "SELECT can_route FROM members WHERE key = ?1";
    let found = db.query_row(query, [key.to_string()], |row| row.get(0));
    Ok(found.optional()?.unwrap_or(false))
}

fn values(route: &Route) -> (String, String, bool) {
    let for_all = route.devices.is_none();
    (
        route.network.to_string(),
        route.gateway.to_string(),
        for_all,
    )
}

fn set_devices(db: &Connection, id: RouteId, route: &Route) -> rusqlite::Result<()> {
    for device in route.devices.iter().flatten() {
        db.execute(
            "INSERT INTO route_devices (route, member)
             VALUES (?1, (SELECT id FROM members WHERE key = ?2))",
            params![id, device.to_string()],
        )?;
    }
    Ok(())
}

pub fn routes(db: &Connection) -> rusqlite::Result<Vec<(RouteId, Route)>> {
    let mut devices = db.prepare(
        "SELECT key FROM route_devices JOIN members ON members.id = member
         WHERE route = ?1 ORDER BY member",
    )?;
    let mut query = db.prepare(
        "SELECT routes.id, network, key, for_all FROM routes
         JOIN members ON members.id = gateway ORDER BY routes.id",
    )?;
    let routes = query.query_map([], |row| {
        let id: RouteId = row.get("id")?;
        let devices = if row.get("for_all")? {
            None
        } else {
            let keys = devices.query_map([id], |row| parsed(row, "key"))?;
            Some(keys.collect::<Result<_, _>>()?)
        };
        let route = Route {
            network: parsed(row, "network")?,
            gateway: parsed(row, "key")?,
            devices,
        };
        Ok((id, route))
    })?;
    routes.collect()
}

/// As it can be saved, or why it can't. `id` is the one that it replaces.
fn checked(db: &Connection, id: Option<RouteId>, mut route: Route) -> Result<Route, Refused> {
    let bad = |text: String| Err(Refused::BadRoute(text));
    let name = |key: &PublicKey| -> Result<String, Refused> {
        Ok(member(db, key)?.ok_or(Refused::NotFound)?.name)
    };
    route.network = private(route.network).map_err(|e| Refused::BadRoute(e.to_string()))?;
    let gateway = name(&route.gateway)?;
    if !can_route(db, &route.gateway)? {
        return Err(Refused::NoGateway(gateway));
    }
    if let Some(devices) = &mut route.devices {
        devices.sort();
        devices.dedup();
        if devices.contains(&route.gateway) {
            return bad(format!("{gateway} is the gateway, so it needs no route"));
        }
        for device in devices {
            name(device)?;
        }
    }
    for (other_id, other) in routes(db)? {
        if Some(other_id) == id || other.network != route.network {
            continue;
        }
        let both = match (&route.devices, &other.devices) {
            (None, None) => "all devices".to_owned(),
            (Some(chosen), None) | (None, Some(chosen)) => names(chosen, name)?,
            (Some(ours), Some(theirs)) => {
                let both = ours.iter().filter(|k| theirs.contains(k));
                names(both, name)?
            }
        };
        if !both.is_empty() {
            return Err(Refused::RouteTaken {
                network: route.network,
                gateway: name(&other.gateway)?,
                devices: both,
            });
        }
    }
    Ok(route)
}

fn names<'a>(
    keys: impl IntoIterator<Item = &'a PublicKey>,
    name: impl Fn(&PublicKey) -> Result<String, Refused>,
) -> Result<String, Refused> {
    let names: Result<Vec<_>, _> = keys.into_iter().map(name).collect();
    Ok(names?.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::Folder;
    use crate::store::tests::{invite, store};

    /// A store with three devices that can be gateways
    fn with_devices(folder: &Folder) -> (Store, [PublicKey; 3]) {
        let mut store = store(folder);
        let names = ["phone", "home", "cabin"];
        let keys = [1, 2, 3].map(|n: u8| PublicKey::from([n; 32]));
        for (name, key) in names.into_iter().zip(keys) {
            let secret = invite(&mut store, name, 0);
            store.join(&secret, key, 0).unwrap();
            store.set_can_route(&key, true).unwrap();
        }
        (store, keys)
    }

    fn route(network: &str, gateway: PublicKey, devices: Option<&[PublicKey]>) -> Route {
        Route {
            network: network.parse().unwrap(),
            gateway,
            devices: devices.map(<[_]>::to_vec),
        }
    }

    #[test]
    fn networks_are_read_as_people_write_them() {
        for (text, network) in [
            (" 192.168.50.0/24 ", "192.168.50.0/24"),
            ("192.168.50.7", "192.168.50.7/32"),
        ] {
            assert_eq!(parse_network(text).unwrap().to_string(), network);
        }
        for bad in ["", "home", "192.168.50", "192.168.50.0/33", "fd00::/8"] {
            assert!(matches!(parse_network(bad), Err(Refused::BadRoute(_))));
        }
    }

    #[test]
    fn routes_are_saved_changed_and_removed() {
        let folder = Folder::new();
        let (mut first, [phone, home, cabin]) = with_devices(&folder);
        let (id, saved) = first
            .add_route(route("192.168.1.5/24", home, None))
            .unwrap();
        let expected = route("192.168.1.0/24", home, None);
        assert_eq!(saved, expected);
        let chosen = route("10.0.0.0/8", home, Some(&[cabin, phone, phone]));
        let (other, _) = first.add_route(chosen).unwrap();
        let chosen = route("10.0.0.0/8", home, Some(&[phone, cabin]));
        let again = store(&folder);
        assert_eq!(again.routes().unwrap(), [(id, expected), (other, chosen)]);

        let new = route("192.168.1.0/25", cabin, Some(&[phone]));
        first.change_route(id, new.clone()).unwrap();
        assert_eq!(first.routes().unwrap()[0], (id, new.clone()));
        assert_eq!(first.remove_route(id).unwrap(), new);
        assert!(matches!(first.remove_route(id), Err(Refused::NoRoute)));
        let error = first.change_route(id, new.clone());
        assert!(matches!(error, Err(Refused::NoRoute)));
        first.remove_route(other).unwrap();
        // Or a page that is still open could change another one
        assert!(first.add_route(new).unwrap().0 > other);
    }

    #[test]
    fn no_device_gets_a_network_twice() {
        let folder = Folder::new();
        let (mut store, [phone, home, cabin]) = with_devices(&folder);
        const NET: &str = "192.168.1.0/24";
        let (id, _) = store.add_route(route(NET, home, Some(&[phone]))).unwrap();
        for (devices, both) in [(None, "phone"), (Some(&[phone, home][..]), "phone")] {
            let error = store.add_route(route(NET, cabin, devices)).unwrap_err();
            let text = error.to_string();
            assert!(text.contains(&format!("applies to {both}")), "{text}");
            assert!(text.contains("through home"), "{text}");
        }
        // Another network, even if it overlaps
        store
            .add_route(route("192.168.1.0/25", cabin, None))
            .unwrap();
        let (other, _) = store.add_route(route(NET, cabin, Some(&[home]))).unwrap();
        // The same as before isn't in its own way
        store
            .change_route(id, route(NET, home, Some(&[phone])))
            .unwrap();
        let error = store.change_route(other, route(NET, cabin, Some(&[phone])));
        assert!(matches!(error, Err(Refused::RouteTaken { .. })));
        store.remove_route(other).unwrap();
        store.change_route(id, route(NET, home, None)).unwrap();
        let error = store.add_route(route(NET, cabin, None)).unwrap_err();
        assert!(error.to_string().contains("applies to all devices"));
    }

    #[test]
    fn routes_that_cannot_work_are_refused() {
        let folder = Folder::new();
        let (mut store, [phone, home, _]) = with_devices(&folder);
        let nobody = PublicKey::from([9; 32]);
        for bad in [
            route("0.0.0.0/0", home, None),
            route("100.64.1.0/24", home, None),
            route("10.0.0.0/8", home, Some(&[home])),
        ] {
            assert!(matches!(store.add_route(bad), Err(Refused::BadRoute(_))));
        }
        for unknown in [
            route("10.0.0.0/8", nobody, None),
            route("10.0.0.0/8", home, Some(&[nobody])),
        ] {
            assert!(matches!(store.add_route(unknown), Err(Refused::NotFound)));
        }
        store.set_can_route(&phone, false).unwrap();
        let error = store.add_route(route("10.0.0.0/8", phone, None));
        assert!(matches!(error, Err(Refused::NoGateway(name)) if name == "phone"));
        assert!(store.routes().unwrap().is_empty());
    }

    #[test]
    fn a_removed_device_takes_its_routes_with_it() {
        let folder = Folder::new();
        let (mut store, [phone, home, cabin]) = with_devices(&folder);
        store.add_route(route("10.0.0.0/8", home, None)).unwrap();
        let chosen = route("192.168.1.0/24", cabin, Some(&[phone]));
        store.add_route(chosen).unwrap();
        store.remove(&home).unwrap();
        store.remove(&phone).unwrap();
        // For none, not for all
        let left: Vec<_> = store.routes().unwrap().into_iter().map(|r| r.1).collect();
        assert_eq!(left, [route("192.168.1.0/24", cabin, Some(&[]))]);
    }
}

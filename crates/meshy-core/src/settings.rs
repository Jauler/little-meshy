//! What the admin can set for devices. The hub stores it and hands it out.
//!
//! There is one set for all devices, and each device can differ in single values. That
//! matters for battery use: the keepalives of one device wake the others, so most values
//! only help when all devices share them. See `doc/battery.md` for the defaults.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

#[cfg(doc)]
use crate::config::MeshPeer;
use crate::config::{is_name, Direct, Mesh, MESH_NET};

/// Where libtelio looks for addresses at which others can reach this device
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Provider {
    Local,
    Stun,
    Upnp,
}

/// How detailed the log is that a device keeps for reports of problems. See `doc/reports.md`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum LogLevel {
    #[default]
    Debug,
    Info,
    Warn,
}

/// Names it doesn't know are ignored, or a newer hub couldn't talk to older devices
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Settings {
    /// How often the relay may wake the device
    pub relay_wake_minutes: u32,
    /// How often the device asks the hub for changes
    pub poll_minutes: u32,
    /// Devices up to version 0.3.0 always use debug
    pub log_level: LogLevel,
    /// Whether devices are found by their names
    pub names: bool,
    /// What these names end with. It has to be the same everywhere, see [`ONLY_FOR_ALL`].
    pub top_level_domain: String,
    /// Who phones ask for all other names
    pub dns_servers: Vec<Ipv4Addr>,

    // The rest are libtelio's features, see `features()` for their names there
    pub providers: Vec<Provider>,
    pub endpoint_interval_secs: u32,
    pub upgrade_bytes_per_sec: u32,
    pub idle_bytes_per_sec: u32,
    pub idle_timeout_secs: u32,
    pub keepalive_direct_secs: u32,
    /// 0 turns it off, except for peers with [`Direct::Always`]
    pub keepalive_relayed_secs: u32,
    /// 0 turns it off
    pub keepalive_stun_secs: u32,
    /// After how much silence the device asks the relay whether it's still there. 0 turns it
    /// off, and TCP keepalives on.
    pub relay_ping_secs: u32,
    /// Only used by devices that don't ping, which includes all up to version 0.3.0
    pub relay_tcp_keepalive_secs: u32,
    pub wireguard_poll_ms: u32,
    pub multicast: bool,
    /// Any other features. They win over the ones above.
    #[cfg_attr(feature = "ts", ts(type = "Record<string, unknown>"))]
    pub extra: Map<String, Value>,
}

/// The settings in which no device can differ
pub const ONLY_FOR_ALL: [&str; 1] = ["top_level_domain"];

/// What a direct path carries per keepalive interval without any use: libtelio pings from
/// both ends, 4 packets of 128 bytes, and WireGuard adds keepalives.
const DIRECT_CHECK_BYTES: u32 = 600;

/// WireGuard's new session every 2 minutes, which can come at the same time as a check
const HANDSHAKE_BYTES: u32 = 280;

/// libtelio averages the speed over this period
const SPEED_WINDOW_SECS: u32 = 10;

/// Values in which a device differs, by the names in [`Settings`]
pub type Overrides = Map<String, Value>;

/// Different for different content
pub(crate) fn short_id(content: &impl Serialize) -> String {
    let digest = Sha256::digest(json!(content).to_string());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            relay_wake_minutes: 10,
            poll_minutes: 5,
            log_level: LogLevel::Debug,
            names: true,
            top_level_domain: "meshy".into(),
            dns_servers: vec![Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(1, 0, 0, 1)],
            providers: vec![Provider::Local, Provider::Stun, Provider::Upnp],
            endpoint_interval_secs: 120,
            upgrade_bytes_per_sec: 120,
            idle_bytes_per_sec: 100,
            idle_timeout_secs: 300,
            keepalive_direct_secs: 25,
            keepalive_relayed_secs: 0,
            keepalive_stun_secs: 0,
            relay_ping_secs: 125,
            relay_tcp_keepalive_secs: 125,
            wireguard_poll_ms: 1000,
            multicast: false,
            extra: Map::new(),
        }
    }
}

impl Settings {
    /// These settings, except for what the device does differently
    pub fn with(&self, overrides: &Overrides) -> Result<Self, serde_json::Error> {
        let mut all = serde_json::to_value(self)?;
        for (name, value) in overrides {
            if all.get(name).is_none() {
                return Err(serde::de::Error::custom(format!(
                    "there is no setting {name}"
                )));
            }
            all[name.as_str()] = value.clone();
        }
        serde_json::from_value(all)
    }

    /// Tells versions of the settings apart, so that a device can say which ones it uses.
    /// What is set for its pairs and the networks it reaches or opens count too, but not who
    /// else is in the mesh.
    /// Only for the hub, see [`Current::settings_id`](crate::hub::Current)
    pub fn id(&self, mesh: &Mesh) -> String {
        let peers = &mesh.peers;
        let special = peers.iter().filter(|p| p.direct != Direct::default());
        let special: Vec<_> = special.map(|p| (p.node.key, p.direct)).collect();
        let with_networks = peers.iter().filter(|p| !p.networks.is_empty());
        let networks: Vec<_> = with_networks.map(|p| (p.node.key, &p.networks)).collect();
        let gateway_to: Vec<_> = mesh.gateway_to.iter().map(|a| a.network).collect();
        short_id(&json!([self, special, networks, gateway_to]))
    }

    /// What has to be corrected, by the name of the value. libtelio wouldn't start with
    /// some of these, and others would make the device unreachable.
    pub fn problems(&self) -> BTreeMap<&'static str, String> {
        let mut problems = BTreeMap::new();
        let mut check = |name, value: u32, min: u32, max: u32, or_off: bool| {
            if !(min..=max).contains(&value) && !(or_off && value == 0) {
                let off = if or_off { ", or turn it off" } else { "" };
                problems.insert(name, format!("use a number from {min} to {max}{off}"));
            }
        };
        // The relay's limits, see `relay_keepalive` in the hub
        check("relay_wake_minutes", self.relay_wake_minutes, 1, 30, false);
        check("poll_minutes", self.poll_minutes, 1, 60, false);
        // libtelio fails to start above 120
        let interval = self.endpoint_interval_secs;
        check("endpoint_interval_secs", interval, 5, 120, false);
        let upgrade = self.upgrade_bytes_per_sec;
        check("upgrade_bytes_per_sec", upgrade, 1, 1_000_000, false);
        // Relayed packets are ignored for 15 s after an upgrade
        check("idle_timeout_secs", self.idle_timeout_secs, 15, 3600, false);
        let direct = self.keepalive_direct_secs;
        check("keepalive_direct_secs", direct, 5, 3600, false);
        let relayed = self.keepalive_relayed_secs;
        check("keepalive_relayed_secs", relayed, 5, 3600, true);
        let stun = self.keepalive_stun_secs;
        check("keepalive_stun_secs", stun, 5, 3600, true);
        check("relay_ping_secs", self.relay_ping_secs, 15, 3600, true);
        let tcp = self.relay_tcp_keepalive_secs;
        check("relay_tcp_keepalive_secs", tcp, 15, 3600, false);
        check(
            "wireguard_poll_ms",
            self.wireguard_poll_ms,
            100,
            60_000,
            false,
        );
        if self.idle_bytes_per_sec > self.upgrade_bytes_per_sec {
            let text = "it can't be more than the speed for going direct";
            problems.insert("idle_bytes_per_sec", text.into());
        }
        // Otherwise a direct path keeps itself busy
        let checks = SPEED_WINDOW_SECS.div_ceil(direct.max(1));
        let least = (checks * DIRECT_CHECK_BYTES + HANDSHAKE_BYTES).div_ceil(SPEED_WINDOW_SECS);
        if self.idle_bytes_per_sec < least {
            let text = "the checks of a direct path alone are more than that. Use at least";
            let or = match checks {
                1 => "",
                _ => " here, or check direct paths less often",
            };
            problems.insert("idle_bytes_per_sec", format!("{text} {least}{or}"));
        }
        if self.providers.is_empty() {
            let text = "without any of these, no direct path can be found";
            problems.insert("providers", text.into());
        }
        if let Some(text) = problem_of_domain(&self.top_level_domain) {
            problems.insert("top_level_domain", text.into());
        }
        if let Some(text) = problem_of_servers(&self.dns_servers) {
            problems.insert("dns_servers", text);
        }
        // The system has to know it too
        let dns = self.extra.get("dns");
        if dns.is_some_and(|dns| !dns.is_object() || dns.get("tld").is_some()) {
            let text = "the top-level domain has a setting of its own, so dns.tld can't be here";
            problems.insert("extra", text.into());
        }
        problems
    }

    /// The features for libtelio, as the JSON it reads. It only takes them when it starts,
    /// so a device needs a new tunnel when they change. When a peer is connected directly
    /// isn't in here, as that comes with the [mesh](MeshPeer).
    pub fn features(&self) -> Value {
        let or_off = |seconds: u32| (seconds > 0).then_some(seconds);
        // Not both, but always one, or nobody would notice a dead connection
        let tcp_keepalive = match self.relay_ping_secs {
            0 => self.relay_tcp_keepalive_secs,
            _ => 0,
        };
        let mut features = json!({
            // Its measurements ping peers. Has to be turned off explicitly.
            "nurse": null,
            "direct": {
                "providers": self.providers,
                "endpoint_interval_secs": self.endpoint_interval_secs,
                // Without it, libtelio ignores what is set for each peer
                "on_demand": {
                    "upgrade_bytes_per_sec": self.upgrade_bytes_per_sec,
                    "idle_bytes_per_sec": self.idle_bytes_per_sec,
                    "idle_timeout_secs": self.idle_timeout_secs,
                },
            },
            "wireguard": {
                "persistent_keepalive": {
                    "vpn": null,
                    "direct": self.keepalive_direct_secs,
                    "proxying": or_off(self.keepalive_relayed_secs),
                    "stun": or_off(self.keepalive_stun_secs),
                },
                "polling": { "wireguard_polling_period": self.wireguard_poll_ms },
            },
            "derp": {
                "derp_keepalive": self.relay_wake_minutes.saturating_mul(60),
                "ping_interval": or_off(self.relay_ping_secs),
                "tcp_keepalive": tcp_keepalive,
                "enable_polling": false,
                // Android's own need Java code to set them up, and small Linux systems
                // have none. Asking the hub also uses built-in ones.
                "use_built_in_root_certificates": true,
            },
            "multicast": self.multicast,
            "dns": { "tld": self.top_level_domain },
        });
        merge(&mut features, &Value::Object(self.extra.clone()));
        features
    }
}

/// libtelio doesn't start with some of these, and with others it refuses the whole mesh
pub(crate) fn problem_of_domain(domain: &str) -> Option<&'static str> {
    if domain.starts_with("xn--") {
        return Some("it can't start with xn--");
    }
    if !is_name(domain) {
        return Some("use 1 to 63 lowercase letters, digits or dashes, with no dash at either end");
    }
    if !domain.contains(|c: char| c.is_ascii_lowercase()) {
        return Some("use at least one letter, as programs take names like a.1 for an address");
    }
    let is_taken = ["local", "localhost"].contains(&domain);
    is_taken.then_some("every computer uses this one for something else already")
}

fn problem_of_servers(servers: &[Ipv4Addr]) -> Option<String> {
    if servers.is_empty() {
        return Some("phones need at least one, or they can't open websites".into());
    }
    let is_bad = |ip: &&Ipv4Addr| {
        let nobody = ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast();
        // Devices would ask themselves, or each other in a circle
        nobody || ip.is_loopback() || MESH_NET.contains(*ip)
    };
    let bad = servers.iter().find(is_bad)?;
    Some(format!(
        "{bad} can't be one, use DNS servers outside the mesh"
    ))
}

fn merge(into: &mut Value, from: &Value) {
    match (into, from) {
        (Value::Object(into), Value::Object(from)) => {
            for (name, value) in from {
                merge(into.entry(name.clone()).or_insert(Value::Null), value);
            }
        }
        (into, from) => *into = from.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{network, route, secret};

    fn overrides(value: Value) -> Overrides {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn the_defaults_are_the_ones_for_batteries() {
        let settings = Settings::default();
        assert!(settings.problems().is_empty());
        // The recommended config of doc/battery.md, with STUN
        let expected = json!({
            "nurse": null,
            "wireguard": {
                "persistent_keepalive":
                    {"vpn": null, "proxying": null, "stun": null, "direct": 25},
                "polling": {"wireguard_polling_period": 1000},
            },
            "derp": {
                "ping_interval": 125,
                "tcp_keepalive": 0,
                "derp_keepalive": 600,
                "enable_polling": false,
                "use_built_in_root_certificates": true,
            },
            "direct": {
                "providers": ["local", "stun", "upnp"],
                "endpoint_interval_secs": 120,
                "on_demand": {
                    "upgrade_bytes_per_sec": 120,
                    "idle_bytes_per_sec": 100,
                    "idle_timeout_secs": 300,
                },
            },
            "multicast": false,
            "dns": {"tld": "meshy"},
        });
        assert_eq!(settings.features(), expected);
    }

    #[test]
    fn a_device_differs_in_single_values() {
        let all = Settings {
            poll_minutes: 15,
            ..Default::default()
        };
        assert_eq!(all.with(&Overrides::new()).unwrap(), all);
        let one = all.with(&overrides(
            json!({"multicast": true, "keepalive_stun_secs": 25}),
        ));
        let one = one.unwrap();
        assert_eq!((one.multicast, one.poll_minutes), (true, 15));
        let keepalives = &one.features()["wireguard"]["persistent_keepalive"];
        assert_eq!(keepalives["stun"], 25);
        for bad in [json!({"colour": 1}), json!({"poll_minutes": "often"})] {
            assert!(all.with(&overrides(bad)).is_err());
        }
        // From a newer hub, or an older one which had more settings
        let newer = r#"{"colour": 1, "direct": "always"}"#;
        let newer: Settings = serde_json::from_str(newer).unwrap();
        assert_eq!(newer, Settings::default());
    }

    #[test]
    fn another_log_level_needs_no_new_tunnel() {
        let all = Settings::default();
        let one = all.with(&overrides(json!({"log_level": "info"}))).unwrap();
        assert_eq!(one.log_level, LogLevel::Info);
        assert_eq!(one.features(), all.features());
        assert_ne!(one.id(&mesh()), all.id(&mesh()));
        assert!(all.with(&overrides(json!({"log_level": "loud"}))).is_err());
    }

    #[test]
    fn only_another_top_level_domain_needs_a_new_tunnel() {
        let all = Settings::default();
        let with = |value| all.with(&overrides(value)).unwrap();
        for same in [json!({"names": false}), json!({"dns_servers": ["9.9.9.9"]})] {
            assert_eq!(with(same.clone()).features(), all.features());
            assert_ne!(with(same).id(&mesh()), all.id(&mesh()));
        }
        let other = with(json!({"top_level_domain": "home"}));
        assert_eq!(other.features()["dns"]["tld"], "home");
        assert!(all
            .with(&overrides(json!({"dns_servers": ["::1"]})))
            .is_err());
    }

    #[test]
    fn bad_top_level_domains_are_refused() {
        let problem = |domain: &str| {
            let settings = Settings {
                top_level_domain: domain.into(),
                ..Default::default()
            };
            settings.problems().remove("top_level_domain")
        };
        for good in ["meshy", "a", "my-home", "com", "x1", &"x".repeat(63)] {
            assert_eq!(problem(good), None, "{good}");
        }
        for bad in [
            "",
            "Meshy",
            "a.b",
            "-a",
            "a-",
            "é",
            "xn--a",
            "xn--bcher-kva",
            "123",
            "local",
            "localhost",
            &"x".repeat(64),
        ] {
            assert!(problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn bad_dns_servers_are_refused() {
        let problem = |servers: &[[u8; 4]]| {
            let settings = Settings {
                dns_servers: servers.iter().map(|ip| (*ip).into()).collect(),
                ..Default::default()
            };
            settings.problems().remove("dns_servers")
        };
        for good in [&[[9, 9, 9, 9]][..], &[[192, 168, 1, 1], [8, 8, 8, 8]]] {
            assert_eq!(problem(good), None);
        }
        assert!(problem(&[]).unwrap().contains("at least one"));
        for bad in [[0; 4], [127, 0, 0, 53], [100, 64, 0, 2], [224, 0, 0, 251]] {
            let text = problem(&[[9, 9, 9, 9], bad]).unwrap();
            assert!(text.starts_with(&Ipv4Addr::from(bad).to_string()), "{text}");
        }
    }

    #[test]
    fn the_top_level_domain_has_one_place() {
        let problem = |extra| {
            let settings = Settings {
                extra: overrides(extra),
                ..Default::default()
            };
            settings.problems().remove("extra")
        };
        assert_eq!(problem(json!({"dns": {"ttl_value": 5}})), None);
        assert!(problem(json!({"dns": {"tld": "home"}})).is_some());
        assert!(problem(json!({"dns": null})).is_some());
    }

    #[test]
    fn other_features_win() {
        let extra = json!({"ipv6": true, "derp": {"poll_keepalive": true}, "direct": null});
        let settings = Settings {
            extra: overrides(extra),
            ..Default::default()
        };
        let features = settings.features();
        assert_eq!(features["ipv6"], true);
        assert_eq!(features["derp"]["poll_keepalive"], true);
        assert_eq!(features["derp"]["tcp_keepalive"], 0);
        assert_eq!(features["direct"], Value::Null);
    }

    #[test]
    fn something_always_checks_the_relay_connection() {
        let settings = Settings {
            relay_ping_secs: 0,
            ..Default::default()
        };
        assert!(settings.problems().is_empty());
        let relay = &settings.features()["derp"];
        assert_eq!(relay["ping_interval"], Value::Null);
        assert_eq!(relay["tcp_keepalive"], 125);
    }

    #[test]
    fn limits_are_explained() {
        let none = Settings {
            relay_wake_minutes: 31,
            poll_minutes: 0,
            providers: vec![],
            endpoint_interval_secs: 121,
            upgrade_bytes_per_sec: 0,
            idle_bytes_per_sec: 1,
            idle_timeout_secs: 14,
            keepalive_direct_secs: 0,
            keepalive_relayed_secs: 4,
            keepalive_stun_secs: 3601,
            relay_ping_secs: 1,
            relay_tcp_keepalive_secs: 1,
            wireguard_poll_ms: 1,
            ..Default::default()
        };
        let problems = none.problems();
        assert_eq!(problems.len(), 13);
        assert_eq!(problems["poll_minutes"], "use a number from 1 to 60");
        assert!(problems["keepalive_relayed_secs"].ends_with("or turn it off"));
    }

    #[test]
    fn a_direct_path_must_be_able_to_get_quiet() {
        let mut settings = Settings {
            keepalive_direct_secs: 5,
            ..Default::default()
        };
        let problem = &settings.problems()["idle_bytes_per_sec"];
        assert!(problem.contains("at least 148 here"), "{problem}");
        settings.idle_bytes_per_sec = 148;
        settings.upgrade_bytes_per_sec = 148;
        assert!(settings.problems().is_empty());

        // The speed around a check counts, however rare the checks are
        settings.keepalive_direct_secs = 25;
        settings.idle_bytes_per_sec = 60;
        let problem = &settings.problems()["idle_bytes_per_sec"];
        assert!(problem.ends_with("at least 88"), "{problem}");
    }

    fn mesh() -> Mesh {
        network(&[1, 2, 3]).mesh_for(&secret(1).public()).unwrap()
    }

    #[test]
    fn versions_can_be_told_apart() {
        let settings = Settings::default();
        assert_eq!(settings.id(&mesh()), Settings::default().id(&mesh()));
        assert_eq!(settings.id(&mesh()).len(), 16);
        let other = settings.with(&overrides(json!({"multicast": true})));
        assert_ne!(other.unwrap().id(&mesh()), settings.id(&mesh()));
        let more = network(&[1, 2, 3, 4]).mesh_for(&secret(1).public());
        assert_eq!(
            settings.id(&more.unwrap()),
            settings.id(&mesh()),
            "others may join"
        );
    }

    #[test]
    fn versions_depend_on_what_is_set_for_pairs() {
        let settings = Settings::default();
        let with = |direct| {
            let mut mesh = mesh();
            mesh.peers[1].direct = direct;
            settings.id(&mesh)
        };
        assert_eq!(with(Direct::Busy), settings.id(&mesh()));
        assert_ne!(with(Direct::Always), settings.id(&mesh()));
        assert_ne!(with(Direct::Always), with(Direct::Never));
    }

    #[test]
    fn versions_depend_on_networks_behind_nodes() {
        let with = |gateway| {
            let mut network = network(&[1, 2, 3]);
            network.routes = vec![route("192.168.1.0/24", gateway, None)];
            let mesh = network.mesh_for(&secret(1).public()).unwrap();
            Settings::default().id(&mesh)
        };
        let ids = [with(1), with(2), with(3), Settings::default().id(&mesh())];
        let different: std::collections::BTreeSet<_> = ids.iter().collect();
        assert_eq!(different.len(), 4);
    }
}

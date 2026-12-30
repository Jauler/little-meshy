//! What the admin can set for devices. The hub stores it and hands it out.
//!
//! There is one set for all devices, and each device can differ in single values. That
//! matters for battery use: the keepalives of one device wake the others, so most values
//! only help when all devices share them. See `doc/battery.md` for the defaults.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Direct {
    /// While there is traffic. Otherwise peers rest on the relay.
    Busy,
    Always,
    Never,
}

/// Where libtelio looks for addresses at which others can reach this device
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Provider {
    Local,
    Stun,
    Upnp,
}

/// Names it doesn't know are ignored, or a newer hub couldn't talk to older devices
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Settings {
    pub direct: Direct,
    /// How often the relay may wake the device
    pub relay_wake_minutes: u32,
    /// How often the device asks the hub for changes
    pub poll_minutes: u32,

    // The rest are libtelio's features, see `features()` for their names there
    pub providers: Vec<Provider>,
    pub endpoint_interval_secs: u32,
    pub upgrade_bytes_per_sec: u32,
    pub idle_bytes_per_sec: u32,
    pub idle_timeout_secs: u32,
    pub keepalive_direct_secs: u32,
    /// 0 turns it off, unless direct paths are always wanted
    pub keepalive_relayed_secs: u32,
    /// 0 turns it off
    pub keepalive_stun_secs: u32,
    pub relay_tcp_keepalive_secs: u32,
    pub wireguard_poll_ms: u32,
    pub multicast: bool,
    /// Any other features. They win over the ones above.
    #[cfg_attr(feature = "ts", ts(type = "Record<string, unknown>"))]
    pub extra: Map<String, Value>,
}

/// libtelio looks for a direct path only once it has a connection through the relay, and
/// without traffic it takes a keepalive to make one.
const FIRST_CONTACT_SECS: u32 = 25;

/// What a direct path carries per keepalive interval without any use: libtelio pings from
/// both ends, 4 packets of 128 bytes, and WireGuard adds keepalives.
const DIRECT_CHECK_BYTES: u32 = 600;

/// WireGuard's new session every 2 minutes, which can come at the same time as a check
const HANDSHAKE_BYTES: u32 = 280;

/// libtelio averages the speed over this period
const SPEED_WINDOW_SECS: u32 = 10;

/// Values in which a device differs, by the names in [`Settings`]
pub type Overrides = Map<String, Value>;

impl Default for Settings {
    fn default() -> Self {
        Self {
            direct: Direct::Busy,
            relay_wake_minutes: 10,
            poll_minutes: 5,
            providers: vec![Provider::Local, Provider::Stun, Provider::Upnp],
            endpoint_interval_secs: 120,
            upgrade_bytes_per_sec: 120,
            idle_bytes_per_sec: 100,
            idle_timeout_secs: 300,
            keepalive_direct_secs: 25,
            keepalive_relayed_secs: 0,
            keepalive_stun_secs: 0,
            relay_tcp_keepalive_secs: 600,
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
    /// Only for the hub, see [`Current::settings_id`](crate::hub::Current)
    pub fn id(&self) -> String {
        let digest = Sha256::digest(json!(self).to_string());
        digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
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
        if self.direct == Direct::Busy && self.idle_bytes_per_sec < least {
            let text = "the checks of a direct path alone are more than that. Use at least";
            let or = match checks {
                1 => "",
                _ => " here, or check direct paths less often",
            };
            problems.insert("idle_bytes_per_sec", format!("{text} {least}{or}"));
        }
        if self.providers.is_empty() && self.direct != Direct::Never {
            let text = "without any of these, no direct path can be found";
            problems.insert("providers", text.into());
        }
        problems
    }

    /// The features for libtelio, as the JSON it reads. It only takes them when it starts,
    /// so a device needs a new tunnel when they change.
    pub fn features(&self) -> Value {
        let or_off = |seconds: u32| (seconds > 0).then_some(seconds);
        let relayed = match (self.direct, self.keepalive_relayed_secs) {
            (Direct::Always, 0) => FIRST_CONTACT_SECS,
            (_, seconds) => seconds,
        };
        let direct = (self.direct != Direct::Never).then(|| {
            let on_demand = (self.direct == Direct::Busy).then(|| {
                json!({
                    "upgrade_bytes_per_sec": self.upgrade_bytes_per_sec,
                    "idle_bytes_per_sec": self.idle_bytes_per_sec,
                    "idle_timeout_secs": self.idle_timeout_secs,
                })
            });
            json!({
                "providers": self.providers,
                "endpoint_interval_secs": self.endpoint_interval_secs,
                "on_demand": on_demand,
            })
        });
        let mut features = json!({
            // Its measurements ping peers. Has to be turned off explicitly.
            "nurse": null,
            "direct": direct,
            "wireguard": {
                "persistent_keepalive": {
                    "vpn": null,
                    "direct": self.keepalive_direct_secs,
                    "proxying": or_off(relayed),
                    "stun": or_off(self.keepalive_stun_secs),
                },
                "polling": { "wireguard_polling_period": self.wireguard_poll_ms },
            },
            "derp": {
                "derp_keepalive": self.relay_wake_minutes.saturating_mul(60),
                "tcp_keepalive": self.relay_tcp_keepalive_secs,
                "enable_polling": false,
                // Android's own need Java code to set them up, and small Linux systems
                // have none. Asking the hub also uses built-in ones.
                "use_built_in_root_certificates": true,
            },
            "multicast": self.multicast,
        });
        merge(&mut features, &Value::Object(self.extra.clone()));
        features
    }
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
                "tcp_keepalive": 600,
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
        });
        assert_eq!(settings.features(), expected);
    }

    #[test]
    fn direct_paths_can_be_permanent_or_off() {
        let of = |direct| {
            let settings = Settings {
                direct,
                ..Default::default()
            };
            let features = settings.features();
            let relayed = &features["wireguard"]["persistent_keepalive"]["proxying"];
            assert_eq!(relayed.is_null(), direct != Direct::Always);
            features["direct"].clone()
        };
        assert_eq!(of(Direct::Always)["on_demand"], Value::Null);
        assert_eq!(of(Direct::Always)["endpoint_interval_secs"], 120);
        assert_eq!(of(Direct::Never), Value::Null);
    }

    #[test]
    fn a_device_differs_in_single_values() {
        let all = Settings {
            poll_minutes: 15,
            ..Default::default()
        };
        assert_eq!(all.with(&Overrides::new()).unwrap(), all);
        let one = all.with(&overrides(
            json!({"direct": "never", "keepalive_stun_secs": 25}),
        ));
        let one = one.unwrap();
        assert_eq!((one.direct, one.poll_minutes), (Direct::Never, 15));
        let keepalives = &one.features()["wireguard"]["persistent_keepalive"];
        assert_eq!(keepalives["stun"], 25);
        for bad in [json!({"colour": 1}), json!({"poll_minutes": "often"})] {
            assert!(all.with(&overrides(bad)).is_err());
        }
        // From a newer hub
        let newer: Settings = serde_json::from_str(r#"{"colour": 1}"#).unwrap();
        assert_eq!(newer, Settings::default());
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
        assert_eq!(features["derp"]["tcp_keepalive"], 600);
        assert_eq!(features["direct"], Value::Null);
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
            relay_tcp_keepalive_secs: 1,
            wireguard_poll_ms: 1,
            ..Default::default()
        };
        let problems = none.problems();
        assert_eq!(problems.len(), 12);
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
        settings.idle_bytes_per_sec = 0;
        settings.direct = Direct::Always;
        assert!(settings.problems().is_empty(), "not needed then");
    }

    #[test]
    fn versions_can_be_told_apart() {
        let settings = Settings::default();
        assert_eq!(settings.id(), Settings::default().id());
        assert_eq!(settings.id().len(), 16);
        let other = settings.with(&overrides(json!({"multicast": true})));
        assert_ne!(other.unwrap().id(), settings.id());
    }
}

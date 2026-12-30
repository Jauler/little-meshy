//! What devices can do for the others, such as collecting logs.
//!
//! A device tells the hub what it offers, and which options that has. The admin decides what
//! runs and with which values, and the hub tells everyone where to find it. Devices have no
//! settings of their own for this. See `doc/hub.md`.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::de::{DeserializeOwned, Error};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::keys::PublicKey;
use crate::settings::short_id;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum ServiceType {
    /// Keeps the logs that others send when something goes wrong
    Logs,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("there is no service {0}")]
pub struct UnknownService(String);

impl ServiceType {
    pub const ALL: &[Self] = &[Self::Logs];

    /// Whether it only makes sense on one device at a time
    pub fn is_single(self) -> bool {
        match self {
            Self::Logs => true,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Logs => "logs",
        }
    }
}

impl fmt::Display for ServiceType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for ServiceType {
    type Err = UnknownService;
    fn from_str(text: &str) -> Result<Self, UnknownService> {
        let mut all = Self::ALL.iter().copied();
        all.find(|t| t.name() == text)
            .ok_or_else(|| UnknownService(text.into()))
    }
}

/// Values by the name of the option
pub type Config = Map<String, Value>;

/// Everything a device can do. Sent when the hub has none or others.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offers {
    /// Chosen by the device. The hub repeats it, see [`Current::offers_id`](crate::hub::Current)
    pub id: String,
    #[serde(deserialize_with = "known")]
    pub services: Vec<Offer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Offer {
    #[serde(rename = "type")]
    pub service: ServiceType,
    /// Where it can be reached at the device's mesh address, over TCP
    pub port: u16,
    #[serde(default)]
    pub options: Vec<ServiceOption>,
}

/// Something the admin can choose. Holds all that a page needs to ask for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ServiceOption {
    pub name: String,
    pub label: String,
    #[serde(default)]
    pub help: String,
    #[serde(flatten)]
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Kind {
    Number {
        min: u32,
        max: u32,
        #[serde(default)]
        unit: String,
        default: u32,
    },
    Switch {
        default: bool,
    },
    Choice {
        choices: Vec<Choice>,
        default: String,
    },
    Text {
        /// In characters
        max_length: u32,
        default: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Choice {
    pub value: String,
    pub label: String,
}

impl Kind {
    pub fn default(&self) -> Value {
        match self {
            Self::Number { default, .. } => (*default).into(),
            Self::Switch { default } => (*default).into(),
            Self::Choice { default, .. } | Self::Text { default, .. } => default.as_str().into(),
        }
    }

    /// What to do about a value that doesn't fit
    pub fn check(&self, value: &Value) -> Result<(), String> {
        let (fits, advice) = match self {
            Self::Number { min, max, .. } => {
                let range = u64::from(*min)..=u64::from(*max);
                let fits = value.as_u64().is_some_and(|n| range.contains(&n));
                (fits, format!("use a whole number from {min} to {max}"))
            }
            Self::Switch { .. } => (value.is_boolean(), "use true or false".into()),
            Self::Choice { choices, .. } => {
                let fits = choices.iter().any(|c| *value == c.value);
                let names: Vec<_> = choices.iter().map(|c| c.value.as_str()).collect();
                (fits, format!("use one of {}", names.join(", ")))
            }
            Self::Text { max_length, .. } => {
                let length = value.as_str().map(|t| t.chars().count());
                let fits = length.is_some_and(|n| n as u64 <= u64::from(*max_length));
                (
                    fits,
                    format!("use a text of at most {max_length} characters"),
                )
            }
        };
        if fits {
            Ok(())
        } else {
            Err(advice)
        }
    }
}

impl Offers {
    /// Mistakes that would only show up once someone changes an option
    pub fn check(&self) -> Result<(), String> {
        let mut services = BTreeSet::new();
        for offer in &self.services {
            let service = offer.service;
            if !services.insert(service) {
                return Err(format!("{service} is offered twice"));
            }
            if offer.port == 0 {
                return Err(format!("{service} has no port"));
            }
            let mut names = BTreeSet::new();
            for ServiceOption { name, kind, .. } in &offer.options {
                if !names.insert(name) {
                    return Err(format!("{service} has the option {name} twice"));
                }
                let bad = |e| format!("the default of {name} for {service} is wrong: {e}");
                kind.check(&kind.default()).map_err(bad)?;
            }
        }
        Ok(())
    }
}

impl Offer {
    /// The values that differ from the defaults, or why some don't work
    pub fn choose(&self, values: Config) -> Result<Config, String> {
        for (name, value) in &values {
            let mut options = self.options.iter();
            let option = options.find(|o| o.name == *name);
            let option = option.ok_or_else(|| format!("there is no option {name}"))?;
            let bad = |e| format!("{}: {e}", option.label);
            option.kind.check(value).map_err(bad)?;
        }
        let is_default = |name: &str, value: &Value| {
            let mut options = self.options.iter();
            options.any(|o| o.name == name && o.kind.default() == *value)
        };
        let values = values.into_iter();
        Ok(values.filter(|(n, v)| !is_default(n, v)).collect())
    }

    /// A value for each option. An update of the device may have changed what fits, so chosen
    /// ones that don't any more are left out.
    pub fn complete(&self, chosen: &Config) -> Config {
        let value = |option: &ServiceOption| {
            let chosen = chosen.get(&option.name);
            let chosen = chosen.filter(|v| option.kind.check(v).is_ok()).cloned();
            chosen.unwrap_or_else(|| option.kind.default())
        };
        let options = self.options.iter();
        options.map(|o| (o.name.clone(), value(o))).collect()
    }

    /// Names of chosen values that [`complete`](Self::complete) leaves out
    pub fn unusable(&self, chosen: &Config) -> Vec<String> {
        let used = self.complete(chosen);
        let unusable = chosen.iter().filter(|(n, v)| used.get(*n) != Some(v));
        unusable.map(|(name, _)| name.clone()).collect()
    }
}

/// Where to find a service
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Service {
    #[serde(rename = "type")]
    pub service: ServiceType,
    pub member: PublicKey,
    pub port: u16,
}

/// What the device that gets this should run
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    #[serde(rename = "type")]
    pub service: ServiceType,
    /// A value for each option
    pub config: Config,
    /// For the [`ServiceReport`]
    pub config_id: String,
}

impl Run {
    pub fn new(service: ServiceType, config: Config) -> Self {
        Self {
            service,
            config_id: short_id(&config),
            config,
        }
    }
}

/// How an offered service is doing
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceReport {
    #[serde(rename = "type")]
    pub service: ServiceType,
    /// The [`Run::config_id`] it runs with, or tried last. Nothing if it's off.
    pub config_id: Option<String>,
    /// Why it doesn't run
    pub problem: Option<String>,
    /// For people, such as how much space is left. Also while it's off, to help choosing.
    #[serde(default)]
    pub summary: String,
}

/// Leaves out services that this version doesn't know yet, so that devices and the hub can be
/// updated one after the other
pub fn known<'de, D: Deserializer<'de>, T: DeserializeOwned>(from: D) -> Result<Vec<T>, D::Error> {
    let all = Vec::<Value>::deserialize(from)?.into_iter();
    let is_known = |v: &Value| match v.get("type").and_then(Value::as_str) {
        Some(name) => name.parse::<ServiceType>().is_ok(),
        // Not from a newer version, but wrong
        None => true,
    };
    let known = all.filter(is_known).map(serde_json::from_value);
    known.collect::<Result<_, _>>().map_err(D::Error::custom)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn offers() -> Value {
        json!({
            "id": "a",
            "services": [{
                "type": "logs",
                "port": 7410,
                "options": [
                    {"name": "max_gb", "label": "Storage limit", "kind": "number",
                     "min": 1, "max": 100, "unit": "GB", "default": 10},
                    {"name": "compress", "label": "Compress", "kind": "switch", "default": true},
                    {"name": "level", "label": "Level", "kind": "choice", "default": "debug",
                     "choices": [{"value": "debug", "label": "All"},
                                 {"value": "info", "label": "Less"}]},
                    {"name": "note", "label": "Note", "kind": "text", "max_length": 3,
                     "default": ""},
                ],
            }],
        })
    }

    fn read(value: Value) -> Offers {
        serde_json::from_value(value).unwrap()
    }

    fn values(value: Value) -> Config {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn names_are_the_same_everywhere() {
        for service in ServiceType::ALL {
            assert_eq!(json!(service), service.to_string());
            assert_eq!(service.to_string().parse(), Ok(*service));
        }
        let error = "files".parse::<ServiceType>().unwrap_err();
        assert_eq!(error.to_string(), "there is no service files");
        assert!(ServiceType::Logs.is_single());
    }

    #[test]
    fn unknown_services_are_skipped_but_mistakes_are_not() {
        let mut newer = offers();
        let list = newer["services"].as_array_mut().unwrap();
        list.push(json!({"type": "teleport", "anything": 1}));
        assert_eq!(read(newer), read(offers()));

        for wrong in [json!({"port": 1}), json!({"type": "logs"}), json!(1)] {
            let wrong = json!({"id": "a", "services": [wrong]});
            assert!(serde_json::from_value::<Offers>(wrong).is_err());
        }
        assert!(serde_json::from_value::<Offers>(json!({"id": "a", "services": 1})).is_err());
    }

    #[test]
    fn values_have_to_fit_their_option() {
        let offer = read(offers()).services.remove(0);
        let good = json!({"max_gb": 100, "compress": false, "level": "info", "note": "ąčę"});
        assert_eq!(offer.choose(values(good.clone())), Ok(values(good.clone())));
        assert_eq!(offer.complete(&values(good.clone())), values(good));

        for (wrong, text) in [
            (
                json!({"max_gb": 0}),
                "Storage limit: use a whole number from 1 to 100",
            ),
            (
                json!({"max_gb": 1.5}),
                "Storage limit: use a whole number from 1 to 100",
            ),
            (json!({"compress": 1}), "Compress: use true or false"),
            (json!({"level": "all"}), "Level: use one of debug, info"),
            (
                json!({"note": "long"}),
                "Note: use a text of at most 3 characters",
            ),
            (json!({"size": 1}), "there is no option size"),
        ] {
            let unusable: Vec<_> = wrong.as_object().unwrap().keys().cloned().collect();
            let wrong = values(wrong);
            assert_eq!(offer.choose(wrong.clone()), Err(text.into()));
            assert_eq!(offer.unusable(&wrong), unusable);
            assert_eq!(offer.complete(&wrong), offer.complete(&Config::new()));
        }
    }

    #[test]
    fn defaults_are_not_kept_as_a_choice() {
        let offer = read(offers()).services.remove(0);
        let defaults = json!({"max_gb": 10, "compress": true, "level": "debug", "note": ""});
        assert_eq!(offer.complete(&Config::new()), values(defaults.clone()));
        assert_eq!(offer.choose(values(defaults)), Ok(Config::new()));
        let one = values(json!({"max_gb": 20, "compress": true}));
        let chosen = offer.choose(one).unwrap();
        assert_eq!(chosen, values(json!({"max_gb": 20})));
        assert_eq!(offer.unusable(&chosen), Vec::<String>::new());
    }

    #[test]
    fn mistakes_in_offers_are_found() {
        assert_eq!(read(offers()).check(), Ok(()));
        let broken = |change: &dyn Fn(&mut Value)| {
            let mut offers = offers();
            change(&mut offers["services"]);
            read(offers).check().unwrap_err()
        };
        let twice = broken(&|s| {
            s.as_array_mut()
                .unwrap()
                .push(json!({"type": "logs", "port": 1}))
        });
        assert_eq!(twice, "logs is offered twice");
        assert_eq!(broken(&|s| s[0]["port"] = json!(0)), "logs has no port");
        let same = broken(&|s| s[0]["options"][1]["name"] = json!("max_gb"));
        assert_eq!(same, "logs has the option max_gb twice");
        let default = broken(&|s| s[0]["options"][0]["default"] = json!(0));
        assert_eq!(
            default,
            "the default of max_gb for logs is wrong: use a whole number from 1 to 100"
        );
    }

    #[test]
    fn the_id_tells_configs_apart() {
        let run = |max| Run::new(ServiceType::Logs, values(json!({"max_gb": max})));
        assert_eq!(run(1), run(1));
        assert_ne!(run(1).config_id, run(2).config_id);
    }
}

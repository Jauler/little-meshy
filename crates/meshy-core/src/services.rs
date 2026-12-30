//! What devices can do for the others, such as collecting logs.
//!
//! A device tells the hub what it offers, and which options that has. The admin decides what
//! runs and with which values, and the hub tells everyone where to find it. Devices have no
//! settings of their own for this. See `doc/services.md`.
//!
//! These are only the messages. [`manager`](crate::manager) runs services.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::keys::PublicKey;
use crate::settings::short_id;

/// Tells services apart in the whole network, such as "logs". Whoever uses a service knows
/// from its name how to talk to it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(type = "string"))]
pub struct ServiceName(Cow<'static, str>);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} can't be the name of a service, use up to 32 of a-z, 0-9 and -")]
pub struct InvalidServiceName(String);

impl TryFrom<String> for ServiceName {
    type Error = InvalidServiceName;
    fn try_from(name: String) -> Result<Self, InvalidServiceName> {
        if is_service_name(name.as_bytes()) {
            Ok(Self(name.into()))
        } else {
            Err(InvalidServiceName(name))
        }
    }
}

const fn is_service_name(mut name: &[u8]) -> bool {
    let fits = !name.is_empty() && name.len() <= 32;
    while let [b'a'..=b'z' | b'0'..=b'9' | b'-', rest @ ..] = name {
        name = rest;
    }
    fits && name.is_empty()
}

impl ServiceName {
    /// For constants, where a wrong name doesn't compile
    pub const fn fixed(name: &'static str) -> Self {
        assert!(is_service_name(name.as_bytes()), "not a service's name");
        Self(Cow::Borrowed(name))
    }
}

impl FromStr for ServiceName {
    type Err = InvalidServiceName;
    fn from_str(name: &str) -> Result<Self, InvalidServiceName> {
        name.to_owned().try_into()
    }
}

impl From<ServiceName> for String {
    fn from(name: ServiceName) -> Self {
        name.0.into_owned()
    }
}

impl fmt::Display for ServiceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Values by the name of the option
pub type Config = Map<String, Value>;

/// Everything a device can do. Sent when the hub has none or others.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offers {
    /// Chosen by the device. The hub repeats it, see [`Current::offers_id`](crate::hub::Current)
    pub id: String,
    pub services: Vec<Offer>,
}

/// How a service describes itself. The hub knows nothing else about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Offer {
    pub name: ServiceName,
    pub title: String,
    #[serde(default)]
    pub help: String,
    /// Whether it only makes sense on one device at a time
    #[serde(default)]
    pub is_single: bool,
    /// Whether it can take another config while it runs
    #[serde(default)]
    pub can_reload: bool,
    #[serde(default)]
    pub options: Vec<ServiceOption>,
    /// The admin can override each
    #[serde(default)]
    pub rules: Rules,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Restart {
    #[default]
    Failure,
    /// Also when it ended by itself without an error
    Always,
    Never,
}

/// How the service manager treats a service. These aren't given to the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Rules {
    pub restart: Restart,
    /// Also restarts it while it works, unless this is 0
    pub restart_every_hours: u32,
    /// Before the first restart. Each further one waits twice as long.
    pub wait_secs: u32,
    pub longest_wait_secs: u32,
    /// How long it may take to get ready or to reload
    pub start_secs: u32,
    pub stop_secs: u32,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            restart: Restart::Failure,
            restart_every_hours: 0,
            wait_secs: 10,
            longest_wait_secs: 300,
            start_secs: 60,
            stop_secs: 10,
        }
    }
}

impl Rules {
    /// Problems are told with the labels of the web page
    pub fn check(&self) -> Result<(), String> {
        for (name, value, min, max) in [
            ("Also restart every", self.restart_every_hours, 0, 24 * 365),
            ("Wait before a restart", self.wait_secs, 1, 24 * 3600),
            ("Longest wait", self.longest_wait_secs, 1, 24 * 3600),
            ("Time to start", self.start_secs, 1, 3600),
            ("Time to stop", self.stop_secs, 1, 300),
        ] {
            if !(min..=max).contains(&value) {
                return Err(format!("{name}: use a whole number from {min} to {max}"));
            }
        }
        if self.longest_wait_secs < self.wait_secs {
            return Err("Longest wait: can't be shorter than the wait before a restart".into());
        }
        Ok(())
    }
}

/// Rules that the admin wants to be different from what the service suggests
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct RuleChoice {
    pub restart: Option<Restart>,
    pub restart_every_hours: Option<u32>,
    pub wait_secs: Option<u32>,
    pub longest_wait_secs: Option<u32>,
    pub start_secs: Option<u32>,
    pub stop_secs: Option<u32>,
}

impl RuleChoice {
    pub fn complete(self, defaults: Rules) -> Rules {
        let or = Option::unwrap_or;
        Rules {
            restart: self.restart.unwrap_or(defaults.restart),
            restart_every_hours: or(self.restart_every_hours, defaults.restart_every_hours),
            wait_secs: or(self.wait_secs, defaults.wait_secs),
            longest_wait_secs: or(self.longest_wait_secs, defaults.longest_wait_secs),
            start_secs: or(self.start_secs, defaults.start_secs),
            stop_secs: or(self.stop_secs, defaults.stop_secs),
        }
    }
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
    pub fn new(services: Vec<Offer>) -> Self {
        Self {
            id: short_id(&services),
            services,
        }
    }

    /// Mistakes that would only show up once someone changes an option
    pub fn check(&self) -> Result<(), String> {
        let mut services = BTreeSet::new();
        for offer in &self.services {
            let service = &offer.name;
            if !services.insert(service) {
                return Err(format!("{service} is offered twice"));
            }
            let bad = |e| format!("the default rules for {service} are wrong: {e}");
            offer.rules.check().map_err(bad)?;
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

/// A service that others can use. It was ready at some point, but may not be reachable now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Service {
    pub name: ServiceName,
    pub member: PublicKey,
    /// How to reach it at the member's mesh address. Only those who use it understand this.
    pub contact: Value,
}

/// What the device that gets this should run
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub name: ServiceName,
    /// A value for each option
    pub config: Config,
    /// For the [`ServiceReport`]
    pub config_id: String,
    #[serde(default)]
    pub rules: Rules,
}

impl Run {
    pub fn new(name: ServiceName, config: Config, rules: Rules) -> Self {
        Self {
            name,
            config_id: short_id(&config),
            config,
            rules,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum ServiceState {
    Starting,
    Running,
    Stopping,
    /// Also while it waits for a restart, and until that worked
    Failed,
    /// By itself, without an error
    Ended,
}

/// In bytes, as JSON. Every device gets the contacts of all services.
pub const MAX_CONTACT: usize = 1024;

/// How a service is doing that isn't off
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceReport {
    pub name: ServiceName,
    pub state: ServiceState,
    /// The newest [`Run::config_id`] it has tried
    pub config_id: String,
    /// Why it failed. If it's running, why it keeps using the config before that.
    pub problem: Option<String>,
    /// Only while it's ready
    pub contact: Option<Value>,
    /// Since it was turned on. Planned ones don't count.
    #[serde(default)]
    pub restarts: u32,
    /// For people, such as how much space is left
    #[serde(default)]
    pub status: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn offers() -> Value {
        json!({
            "id": "a",
            "services": [{
                "name": "logs",
                "title": "Log collector",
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
    fn names_are_simple() {
        let name: ServiceName = "log-collector2".parse().unwrap();
        assert_eq!(name, ServiceName::fixed("log-collector2"));
        assert_eq!(json!(name), "log-collector2");
        assert_eq!(
            serde_json::from_value::<ServiceName>(json!(name)).unwrap(),
            name
        );
        for bad in ["", "Logs", "a b", "a/b", "ą", &"a".repeat(33)] {
            assert!(bad.parse::<ServiceName>().is_err(), "{bad}");
        }
        let error = "a/b".parse::<ServiceName>().unwrap_err().to_string();
        assert!(error.starts_with("\"a/b\" can't be the name"), "{error}");
    }

    #[test]
    fn rules_can_be_overridden_one_by_one() {
        let defaults = Rules::default();
        assert_eq!(defaults.check(), Ok(()));
        assert_eq!(RuleChoice::default().complete(defaults), defaults);
        let choice = json!({"restart": "always", "stop_secs": 30});
        let choice: RuleChoice = serde_json::from_value(choice).unwrap();
        let expected = Rules {
            restart: Restart::Always,
            stop_secs: 30,
            ..defaults
        };
        assert_eq!(choice.complete(defaults), expected);
        assert!(serde_json::from_value::<RuleChoice>(json!({"wait": 1})).is_err());
    }

    #[test]
    fn rules_have_limits() {
        let with = |json| serde_json::from_value::<Rules>(json).unwrap().check();
        let zero = with(json!({"stop_secs": 0})).unwrap_err();
        assert_eq!(zero, "Time to stop: use a whole number from 1 to 300");
        let order = with(json!({"wait_secs": 60, "longest_wait_secs": 30})).unwrap_err();
        assert_eq!(
            order,
            "Longest wait: can't be shorter than the wait before a restart"
        );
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
                .push(json!({"name": "logs", "title": "Again"}))
        });
        assert_eq!(twice, "logs is offered twice");
        let rules = broken(&|s| s[0]["rules"] = json!({"start_secs": 0}));
        assert_eq!(
            rules,
            "the default rules for logs are wrong: Time to start: use a whole number from 1 to 3600"
        );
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
        let run = |max, rules| {
            let config = values(json!({"max_gb": max}));
            Run::new("logs".parse().unwrap(), config, rules)
        };
        let defaults = Rules::default();
        assert_eq!(run(1, defaults), run(1, defaults));
        assert_ne!(run(1, defaults).config_id, run(2, defaults).config_id);
        // Changing them must not look like another config
        let other = Rules {
            stop_secs: 1,
            ..defaults
        };
        assert_eq!(run(1, defaults).config_id, run(1, other).config_id);

        let offer = read(offers()).services;
        assert_eq!(Offers::new(offer.clone()), Offers::new(offer.clone()));
        assert_ne!(Offers::new(offer).id, Offers::new(vec![]).id);
    }
}

//! Members and invites, kept in one JSON file.

use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use meshy_core::config::{is_name, Network, Node, Relay, MESH_NET, NAME_RULE};
use meshy_core::hub::InviteSecret;
use meshy_core::keys::PublicKey;
use meshy_core::settings::{Overrides, Settings};
use serde::{Deserialize, Serialize};
use tracing::{debug, info};

use crate::files::{self, FileError};

/// Seconds since 1970
pub type Time = u64;

/// Used and expired invites are remembered this long, to say what is wrong with them
const REMEMBER: Time = 7 * 24 * 3600;
const FIRST_IP: Ipv4Addr = Ipv4Addr::new(100, 64, 1, 1);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub name: String,
    pub ip: Ipv4Addr,
    pub key: PublicKey,
    pub joined_at: Time,
    /// Where it differs from the settings for all
    #[serde(default)]
    pub overrides: Overrides,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredInvite {
    name: String,
    ip: Ipv4Addr,
    /// Of the secret, which is only known to who got the invite
    hash: String,
    expires_at: Time,
    used: bool,
}

/// An invite that can still be used
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct OpenInvite {
    pub id: String,
    pub name: String,
    pub ip: Ipv4Addr,
    #[cfg_attr(test, ts(type = "number"))]
    pub expires_at: Time,
}

impl StoredInvite {
    fn is_open(&self, now: Time) -> bool {
        !self.used && now < self.expires_at
    }

    fn open(&self) -> OpenInvite {
        OpenInvite {
            // Enough to tell invites apart, and useless for joining
            id: self.hash.chars().take(12).collect(),
            name: self.name.clone(),
            ip: self.ip,
            expires_at: self.expires_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    /// Addresses are never given out twice. Until all devices know that a member is gone,
    /// they would send its traffic to the new one.
    next_ip: Ipv4Addr,
    /// For all members, except for what they do differently
    #[serde(default)]
    settings: Settings,
    members: Vec<Member>,
    invites: Vec<StoredInvite>,
}

/// Why something wasn't done
#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("{NAME_RULE}")]
    BadName,
    #[error("the name {0} is already taken by a member or an open invite")]
    NameTaken(String),
    #[error("there are no free addresses left")]
    NoAddress,
    #[error("the hub doesn't know this invite")]
    UnknownInvite,
    #[error("this invite was already used, or it has expired")]
    InviteOver,
    #[error("this key already belongs to a member")]
    AlreadyMember,
    #[error("there is no such member or invite")]
    NotFound,
    #[error("these settings don't work: {0}")]
    BadSettings(String),
    #[error("can't save the change: {0}")]
    Storage(#[from] io::Error),
}

pub struct Store {
    path: PathBuf,
    state: State,
    /// When a member last asked for something. Not saved, as that would mean writing the
    /// file all the time.
    last_seen: HashMap<PublicKey, Time>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, FileError> {
        let state = match std::fs::read(path) {
            Ok(text) => serde_json::from_slice(&text).map_err(|e| FileError::new(path, e))?,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                info!(path = %path.display(), "starting without members");
                State {
                    next_ip: FIRST_IP,
                    settings: Settings::default(),
                    members: vec![],
                    invites: vec![],
                }
            }
            Err(e) => return Err(FileError::new(path, e)),
        };
        Ok(Self {
            path: path.to_owned(),
            state,
            last_seen: HashMap::new(),
        })
    }

    /// Changes are only visible once they are saved
    fn change<T>(
        &mut self,
        change: impl FnOnce(&mut State) -> Result<T, Refused>,
    ) -> Result<T, Refused> {
        let mut state = self.state.clone();
        let result = change(&mut state)?;
        let text = serde_json::to_vec_pretty(&state).map_err(io::Error::from)?;
        files::write(&self.path, &text)?;
        debug!(members = state.members.len(), "saved");
        self.state = state;
        Ok(result)
    }

    pub fn invite(
        &mut self,
        name: &str,
        secret: &InviteSecret,
        now: Time,
        expires_at: Time,
    ) -> Result<OpenInvite, Refused> {
        if !is_name(name) {
            return Err(Refused::BadName);
        }
        self.change(|state| {
            let taken = state.members.iter().any(|m| m.name == name)
                || (state.invites.iter()).any(|i| i.name == name && i.is_open(now));
            if taken {
                return Err(Refused::NameTaken(name.to_owned()));
            }
            state.invites.retain(|i| now < i.expires_at + REMEMBER);
            let ip = state.next_ip;
            if !MESH_NET.contains(&ip) {
                return Err(Refused::NoAddress);
            }
            state.next_ip = after(ip);
            let invite = StoredInvite {
                name: name.to_owned(),
                ip,
                hash: hash(secret),
                expires_at,
                used: false,
            };
            state.invites.push(invite.clone());
            Ok(invite.open())
        })
    }

    /// The caller has checked that the device has the private key
    pub fn join(
        &mut self,
        secret: &InviteSecret,
        key: PublicKey,
        now: Time,
    ) -> Result<Member, Refused> {
        let hash = hash(secret);
        self.change(|state| {
            let invite = state.invites.iter_mut().find(|i| i.hash == hash);
            let invite = invite.ok_or(Refused::UnknownInvite)?;
            // Comes first, so a device that missed the answer learns that it's in
            if state.members.iter().any(|m| m.key == key) {
                return Err(Refused::AlreadyMember);
            }
            if !invite.is_open(now) {
                return Err(Refused::InviteOver);
            }
            invite.used = true;
            let member = Member {
                name: invite.name.clone(),
                ip: invite.ip,
                key,
                joined_at: now,
                overrides: Overrides::new(),
            };
            state.members.push(member.clone());
            Ok(member)
        })
    }

    pub fn remove(&mut self, key: &PublicKey) -> Result<Member, Refused> {
        let member = self.change(|state| {
            let position = state.members.iter().position(|m| m.key == *key);
            Ok(state.members.remove(position.ok_or(Refused::NotFound)?))
        })?;
        self.last_seen.remove(key);
        Ok(member)
    }

    pub fn cancel(&mut self, id: &str, now: Time) -> Result<OpenInvite, Refused> {
        self.change(|state| {
            let mut open = state.invites.iter_mut().filter(|i| i.is_open(now));
            let invite = open.find(|i| i.open().id == id).ok_or(Refused::NotFound)?;
            invite.used = true;
            Ok(invite.open())
        })
    }

    pub fn settings(&self) -> &Settings {
        &self.state.settings
    }

    pub fn set_settings(&mut self, settings: Settings) -> Result<(), Refused> {
        self.change(|state| {
            check(&settings, "all devices")?;
            // Each may be fine alone but not together
            for member in &state.members {
                check(&combine(&settings, &member.overrides)?, &member.name)?;
            }
            state.settings = settings;
            Ok(())
        })
    }

    pub fn set_overrides(
        &mut self,
        key: &PublicKey,
        overrides: Overrides,
    ) -> Result<Member, Refused> {
        self.change(|state| {
            let member = state.members.iter_mut().find(|m| m.key == *key);
            let member = member.ok_or(Refused::NotFound)?;
            check(&combine(&state.settings, &overrides)?, &member.name)?;
            member.overrides = overrides;
            Ok(member.clone())
        })
    }

    pub fn member(&self, key: &PublicKey) -> Option<&Member> {
        self.state.members.iter().find(|m| m.key == *key)
    }

    /// The settings a member should use
    pub fn settings_of(&self, member: &Member) -> Result<Settings, Refused> {
        combine(&self.state.settings, &member.overrides)
    }

    pub fn is_member(&self, key: &PublicKey) -> bool {
        self.member(key).is_some()
    }

    pub fn seen(&mut self, key: PublicKey, now: Time) {
        self.last_seen.insert(key, now);
    }

    pub fn members(&self) -> impl Iterator<Item = (&Member, Option<Time>)> {
        let members = self.state.members.iter();
        members.map(|m| (m, self.last_seen.get(&m.key).copied()))
    }

    pub fn invites(&self, now: Time) -> Vec<OpenInvite> {
        let open = self.state.invites.iter().filter(|i| i.is_open(now));
        open.map(StoredInvite::open).collect()
    }

    pub fn network(&self, relay: &Relay) -> Network {
        let nodes = self.state.members.iter().map(|m| Node {
            name: m.name.clone(),
            ip: m.ip,
            key: m.key,
        });
        Network {
            nodes: nodes.collect(),
            relays: vec![relay.clone()],
        }
    }
}

fn combine(settings: &Settings, overrides: &Overrides) -> Result<Settings, Refused> {
    let bad = |e: serde_json::Error| Refused::BadSettings(e.to_string());
    settings.with(overrides).map_err(bad)
}

fn check(settings: &Settings, whose: &str) -> Result<(), Refused> {
    match settings.problems().first_key_value() {
        None => Ok(()),
        Some((name, text)) => Err(Refused::BadSettings(format!("{name} of {whose}: {text}"))),
    }
}

fn hash(secret: &InviteSecret) -> String {
    URL_SAFE_NO_PAD.encode(secret.hash())
}

/// The next address, leaving out those that look like a network or broadcast address
fn after(ip: Ipv4Addr) -> Ipv4Addr {
    let next = ip.to_bits() + 1;
    let skip = if next % 256 == 255 { 2 } else { 0 };
    Ipv4Addr::from_bits(next + skip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::Folder;

    const DAY: Time = 24 * 3600;

    fn store(folder: &Folder) -> Store {
        Store::open(&folder.0.join("state.json")).unwrap()
    }

    fn invite(store: &mut Store, name: &str, now: Time) -> InviteSecret {
        let secret = InviteSecret::generate().unwrap();
        store.invite(name, &secret, now, now + DAY).unwrap();
        secret
    }

    #[test]
    fn members_survive_a_restart() {
        let folder = Folder::new();
        let mut first = store(&folder);
        let secret = invite(&mut first, "phone", 0);
        let member = first.join(&secret, [1; 32].into(), 5).unwrap();
        assert_eq!((member.name.as_str(), member.ip), ("phone", FIRST_IP));
        invite(&mut first, "laptop", 0);

        let again = store(&folder);
        assert!(again.is_member(&[1; 32].into()));
        assert_eq!(again.members().next(), Some((&member, None)));
        assert_eq!(again.invites(0), first.invites(0));
    }

    #[test]
    fn an_invite_works_once_and_not_forever() {
        let folder = Folder::new();
        let mut store = store(&folder);
        let secret = invite(&mut store, "phone", 0);
        let unknown = InviteSecret::generate().unwrap();
        let error = store.join(&unknown, [1; 32].into(), 0).unwrap_err();
        assert!(matches!(error, Refused::UnknownInvite));

        store.join(&secret, [1; 32].into(), DAY - 1).unwrap();
        let error = store.join(&secret, [1; 32].into(), 0).unwrap_err();
        assert!(matches!(error, Refused::AlreadyMember));
        let error = store.join(&secret, [2; 32].into(), 0).unwrap_err();
        assert!(matches!(error, Refused::InviteOver));

        let late = invite(&mut store, "laptop", 0);
        let error = store.join(&late, [2; 32].into(), DAY).unwrap_err();
        assert!(matches!(error, Refused::InviteOver));
        assert_eq!(store.members().count(), 1);
    }

    #[test]
    fn names_are_valid_and_unique() {
        let folder = Folder::new();
        let mut store = store(&folder);
        let secret = invite(&mut store, "phone", 0);
        let try_invite = |store: &mut Store, name: &str, now| {
            store.invite(name, &InviteSecret::generate().unwrap(), now, now + DAY)
        };
        for bad in ["", "My Phone"] {
            let error = try_invite(&mut store, bad, 0).unwrap_err();
            assert!(matches!(error, Refused::BadName));
        }
        let error = try_invite(&mut store, "phone", 0).unwrap_err();
        assert!(matches!(error, Refused::NameTaken(_)), "open invite");
        store.join(&secret, [1; 32].into(), 0).unwrap();
        let error = try_invite(&mut store, "phone", 2 * DAY).unwrap_err();
        assert!(matches!(error, Refused::NameTaken(_)), "member");

        invite(&mut store, "laptop", 0);
        try_invite(&mut store, "laptop", DAY).unwrap();
    }

    #[test]
    fn a_removed_member_leaves_its_name_but_not_its_address() {
        let folder = Folder::new();
        let mut store = store(&folder);
        let secret = invite(&mut store, "phone", 0);
        let old = store.join(&secret, [1; 32].into(), 0).unwrap();
        store.seen(old.key, 7);
        assert_eq!(store.members().next(), Some((&old, Some(7))));
        assert_eq!(store.remove(&old.key).unwrap(), old);
        assert!(matches!(store.remove(&old.key), Err(Refused::NotFound)));

        let secret = invite(&mut store, "phone", 0);
        let new = store.join(&secret, old.key, 0).unwrap();
        assert_ne!(new.ip, old.ip);
        assert_eq!(store.members().next(), Some((&new, None)));
    }

    #[test]
    fn open_invites_can_be_cancelled() {
        let folder = Folder::new();
        let mut store = store(&folder);
        let secret = invite(&mut store, "phone", 0);
        let id = store.invites(0)[0].id.clone();
        assert_eq!(store.cancel(&id, 0).unwrap().name, "phone");
        assert!(store.invites(0).is_empty());
        assert!(matches!(store.cancel(&id, 0), Err(Refused::NotFound)));
        let error = store.join(&secret, [1; 32].into(), 0).unwrap_err();
        assert!(matches!(error, Refused::InviteOver));
    }

    #[test]
    fn old_invites_are_forgotten() {
        let folder = Folder::new();
        let mut store = store(&folder);
        invite(&mut store, "phone", 0);
        invite(&mut store, "laptop", DAY);
        assert_eq!(store.state.invites.len(), 2);
        invite(&mut store, "nas", 8 * DAY);
        let names: Vec<_> = store.state.invites.iter().map(|i| &i.name).collect();
        assert_eq!(names, ["laptop", "nas"]);
    }

    #[test]
    fn a_change_that_cannot_be_saved_does_not_happen() {
        let folder = Folder::new();
        let mut store = store(&folder);
        let secret = invite(&mut store, "phone", 0);
        // A folder can't be replaced by a file
        store.path = folder.0.clone();
        std::fs::write(folder.0.join("full"), "").unwrap();
        let error = store.join(&secret, [1; 32].into(), 0).unwrap_err();
        assert!(matches!(error, Refused::Storage(_)));
        assert!(!store.is_member(&[1; 32].into()));
        assert_eq!(store.invites(0).len(), 1);
    }

    #[test]
    fn a_damaged_file_is_not_replaced() {
        let folder = Folder::new();
        let path = folder.0.join("state.json");
        std::fs::write(&path, "{").unwrap();
        assert!(Store::open(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{");
    }

    #[test]
    fn the_secret_is_not_saved() {
        let folder = Folder::new();
        let secret = String::from(invite(&mut store(&folder), "phone", 0));
        let text = std::fs::read_to_string(folder.0.join("state.json")).unwrap();
        assert!(!text.contains(&secret));
    }

    fn overrides(value: serde_json::Value) -> Overrides {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn settings_are_checked_and_saved() {
        let folder = Folder::new();
        let mut first = store(&folder);
        let secret = invite(&mut first, "phone", 0);
        let phone = first.join(&secret, [1; 32].into(), 0).unwrap();
        let different = overrides(serde_json::json!({"upgrade_bytes_per_sec": 200}));
        first.set_overrides(&phone.key, different).unwrap();
        for bad in [
            serde_json::json!({"poll_minutes": 0}),
            serde_json::json!({"colour": 1}),
        ] {
            let error = first.set_overrides(&phone.key, overrides(bad));
            assert!(matches!(error, Err(Refused::BadSettings(_))));
        }
        let error = first.set_overrides(&[9; 32].into(), Overrides::new());
        assert!(matches!(error, Err(Refused::NotFound)));

        // Fine alone, but not with what the phone does differently
        let settings = |idle_bytes_per_sec| Settings {
            idle_bytes_per_sec,
            ..Default::default()
        };
        let error = first.set_settings(settings(300)).unwrap_err().to_string();
        assert!(error.contains("idle_bytes_per_sec of phone"), "{error}");
        first.set_settings(settings(150)).unwrap();

        let again = store(&folder);
        let phone = again.member(&phone.key).unwrap();
        let used = again.settings_of(phone).unwrap();
        assert_eq!(
            (used.idle_bytes_per_sec, used.upgrade_bytes_per_sec),
            (150, 200)
        );
    }

    #[test]
    fn files_from_before_there_were_settings_still_work() {
        let folder = Folder::new();
        let old = r#"{"next_ip": "100.64.1.2", "invites": [], "members": [{"name": "phone",
            "ip": "100.64.1.1", "key": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=",
            "joined_at": 5}]}"#;
        std::fs::write(folder.0.join("state.json"), old).unwrap();
        let store = store(&folder);
        assert_eq!(store.settings(), &Settings::default());
        assert!(store.is_member(&[1; 32].into()));
    }

    #[test]
    fn addresses_stay_inside_the_mesh() {
        assert_eq!(after(FIRST_IP), Ipv4Addr::new(100, 64, 1, 2));
        let last = Ipv4Addr::new(100, 64, 1, 254);
        assert_eq!(after(last), Ipv4Addr::new(100, 64, 2, 1));
        let folder = Folder::new();
        let mut store = store(&folder);
        store.state.next_ip = after(Ipv4Addr::new(100, 127, 255, 254));
        let secret = InviteSecret::generate().unwrap();
        let error = store.invite("phone", &secret, 0, 1).unwrap_err();
        assert!(matches!(error, Refused::NoAddress));
    }
}

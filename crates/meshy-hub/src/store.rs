//! Members, invites and settings, kept in the [database](crate::db).

mod pairs;
mod routes;
mod services;
mod traffic;

use std::collections::HashMap;
use std::error::Error;
use std::net::Ipv4Addr;
use std::path::Path;
use std::str::FromStr;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ipnet::Ipv4Net;
use meshy_core::config::{is_name, Network, Node, Relay, MESH_NET, NAME_RULE};
use meshy_core::hub::InviteSecret;
use meshy_core::keys::PublicKey;
use meshy_core::services::ServiceName;
use meshy_core::settings::{Overrides, Settings, ONLY_FOR_ALL};
use rusqlite::types::Type;
use rusqlite::{named_params, params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::db;
use crate::files::FileError;

pub use routes::{parse_network, RouteId};
pub use services::Entry;
#[cfg(test)]
pub use traffic::{DeviceTraffic, Paths};
pub use traffic::{History, PairTraffic, KEEP_HOURS};

/// Seconds since 1970
pub type Time = u64;

/// Used and expired invites are remembered this long, to say what is wrong with them
const REMEMBER: Time = 7 * 24 * 3600;
/// Whether an invite can still be used, in SQL
const IS_OPEN: &str = "NOT used AND :now < expires_at";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub ip: Ipv4Addr,
    pub key: PublicKey,
    pub joined_at: Time,
    /// Where it differs from the settings for all
    pub overrides: Overrides,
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
    #[error("a pair is two different devices")]
    SameDevice,
    #[error("this service can't work like that: {0}")]
    BadService(String),
    #[error("this device doesn't offer {0}")]
    NotOffered(ServiceName),
    #[error("this route can't work: {0}")]
    BadRoute(String),
    #[error("{0} can't be a gateway. That needs Linux, and a version of meshyd that can do it")]
    NoGateway(String),
    #[error(
        "there is a route to {network} through {gateway} already, which also applies to {devices}"
    )]
    RouteTaken {
        network: Ipv4Net,
        gateway: String,
        devices: String,
    },
    #[error("there is no such route")]
    NoRoute,
    #[error("nobody transfers that much")]
    BadTraffic,
    #[error("the database doesn't work: {0}")]
    Storage(#[from] rusqlite::Error),
}

pub struct Store {
    db: Connection,
    /// When a member last asked for something. Not saved, as that would mean writing all
    /// the time.
    last_seen: HashMap<PublicKey, Time>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, FileError> {
        Ok(Self {
            db: db::open(path)?,
            last_seen: HashMap::new(),
        })
    }

    /// Everything is saved when this returns, or nothing if it fails
    fn change<T>(
        &mut self,
        change: impl FnOnce(&Connection) -> Result<T, Refused>,
    ) -> Result<T, Refused> {
        // Takes the lock before reading, so nothing changes until it writes
        let behavior = TransactionBehavior::Immediate;
        let transaction = self.db.transaction_with_behavior(behavior)?;
        let result = change(&transaction)?;
        transaction.commit()?;
        debug!("saved");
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
        self.change(|db| {
            let taken = "SELECT EXISTS (SELECT 1 FROM members WHERE name = ?1)";
            if db.query_row(taken, [name], |row| row.get(0))?
                || open_invites(db, now)?.iter().any(|i| i.name == name)
            {
                return Err(Refused::NameTaken(name.to_owned()));
            }
            let old = "DELETE FROM invites WHERE expires_at + ?1 <= ?2";
            db.execute(old, [REMEMBER, now])?;
            let ip = db.query_row("SELECT next_ip FROM hub", [], |row| parsed(row, "next_ip"))?;
            if !MESH_NET.contains(&ip) {
                return Err(Refused::NoAddress);
            }
            // Addresses are never given out twice. Until all devices know that a member is
            // gone, they would send its traffic to the new one.
            db.execute("UPDATE hub SET next_ip = ?1", [after(ip).to_string()])?;
            let hash = hash(secret);
            db.execute(
                "INSERT INTO invites (name, ip, hash, expires_at, used)
                 VALUES (?1, ?2, ?3, ?4, FALSE)",
                params![name, ip.to_string(), hash, expires_at],
            )?;
            let invite = "SELECT * FROM invites WHERE hash = ?1";
            Ok(db.query_row(invite, [hash], open_invite)?)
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
        self.change(|db| {
            let query =
                format!("SELECT name, ip, {IS_OPEN} AS open FROM invites WHERE hash = :hash");
            let invite = db
                .query_row(&query, named_params! {":now": now, ":hash": hash}, |row| {
                    Ok((
                        row.get("name")?,
                        parsed(row, "ip")?,
                        row.get::<_, bool>("open")?,
                    ))
                })
                .optional()?;
            let (name, ip, is_open) = invite.ok_or(Refused::UnknownInvite)?;
            // Comes first, so a device that missed the answer learns that it's in
            if member(db, &key)?.is_some() {
                return Err(Refused::AlreadyMember);
            }
            if !is_open {
                return Err(Refused::InviteOver);
            }
            db.execute("UPDATE invites SET used = TRUE WHERE hash = ?1", [hash])?;
            let member = Member {
                name,
                ip,
                key,
                joined_at: now,
                overrides: Overrides::new(),
            };
            db.execute(
                "INSERT INTO members (name, ip, key, joined_at, overrides)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    member.name,
                    ip.to_string(),
                    key.to_string(),
                    now,
                    to_json(&member.overrides)?
                ],
            )?;
            Ok(member)
        })
    }

    pub fn remove(&mut self, key: &PublicKey) -> Result<Member, Refused> {
        let member = self.change(|db| {
            let member = member(db, key)?.ok_or(Refused::NotFound)?;
            db.execute("DELETE FROM members WHERE key = ?1", [key.to_string()])?;
            Ok(member)
        })?;
        self.last_seen.remove(key);
        Ok(member)
    }

    pub fn cancel(&mut self, id: &str, now: Time) -> Result<OpenInvite, Refused> {
        self.change(|db| {
            let mut open = open_invites(db, now)?.into_iter();
            let invite = open.find(|i| i.id == id).ok_or(Refused::NotFound)?;
            // The address is never used again, so it stands for the invite
            let cancel = "UPDATE invites SET used = TRUE WHERE ip = ?1";
            db.execute(cancel, [invite.ip.to_string()])?;
            Ok(invite)
        })
    }

    /// For all members, except for what they do differently
    pub fn settings(&self) -> Result<Settings, Refused> {
        Ok(settings(&self.db)?)
    }

    pub fn set_settings(&mut self, settings: Settings) -> Result<(), Refused> {
        self.change(|db| {
            check(&settings, "all devices")?;
            // Each may be fine alone but not together
            for member in members(db)? {
                check(&combine(&settings, &member.overrides)?, &member.name)?;
            }
            db.execute("UPDATE hub SET settings = ?1", [to_json(&settings)?])?;
            Ok(())
        })
    }

    pub fn set_overrides(
        &mut self,
        key: &PublicKey,
        overrides: Overrides,
    ) -> Result<Member, Refused> {
        self.change(|db| {
            let mut member = member(db, key)?.ok_or(Refused::NotFound)?;
            if let Some(name) = ONLY_FOR_ALL.iter().find(|n| overrides.contains_key(**n)) {
                let text = format!("{name} has to be the same for all devices");
                return Err(Refused::BadSettings(text));
            }
            check(&combine(&settings(db)?, &overrides)?, &member.name)?;
            let change = "UPDATE members SET overrides = ?1 WHERE key = ?2";
            db.execute(change, [to_json(&overrides)?, key.to_string()])?;
            member.overrides = overrides;
            Ok(member)
        })
    }

    pub fn member(&self, key: &PublicKey) -> Result<Option<Member>, Refused> {
        Ok(member(&self.db, key)?)
    }

    /// The settings a member should use
    pub fn settings_of(&self, member: &Member) -> Result<Settings, Refused> {
        combine(&self.settings()?, &member.overrides)
    }

    pub fn is_member(&self, key: &PublicKey) -> Result<bool, Refused> {
        Ok(self.member(key)?.is_some())
    }

    pub fn seen(&mut self, key: PublicKey, now: Time) {
        self.last_seen.insert(key, now);
    }

    /// In the order they joined, with the time they were last seen
    pub fn members(&self) -> Result<Vec<(Member, Option<Time>)>, Refused> {
        let members = members(&self.db)?.into_iter();
        let members = members.map(|m| {
            let last_seen = self.last_seen.get(&m.key).copied();
            (m, last_seen)
        });
        Ok(members.collect())
    }

    pub fn invites(&self, now: Time) -> Result<Vec<OpenInvite>, Refused> {
        Ok(open_invites(&self.db, now)?)
    }

    pub fn network(&self, relay: &Relay) -> Result<Network, Refused> {
        let nodes = members(&self.db)?.into_iter().map(|m| Node {
            name: m.name,
            ip: m.ip,
            key: m.key,
        });
        Ok(Network {
            nodes: nodes.collect(),
            pairs: pairs::pairs(&self.db)?,
            routes: self.routes()?.into_iter().map(|(_, r)| r).collect(),
            relays: vec![relay.clone()],
        })
    }
}

fn settings(db: &Connection) -> rusqlite::Result<Settings> {
    db.query_row("SELECT settings FROM hub", [], |row| {
        from_json(row, "settings")
    })
}

fn members(db: &Connection) -> rusqlite::Result<Vec<Member>> {
    let mut query = db.prepare("SELECT * FROM members ORDER BY id")?;
    let members = query.query_map([], read_member)?;
    members.collect()
}

fn member(db: &Connection, key: &PublicKey) -> rusqlite::Result<Option<Member>> {
    let query = "SELECT * FROM members WHERE key = ?1";
    db.query_row(query, [key.to_string()], read_member)
        .optional()
}

fn read_member(row: &Row) -> rusqlite::Result<Member> {
    Ok(Member {
        name: row.get("name")?,
        ip: parsed(row, "ip")?,
        key: parsed(row, "key")?,
        joined_at: row.get("joined_at")?,
        overrides: from_json(row, "overrides")?,
    })
}

fn open_invites(db: &Connection, now: Time) -> rusqlite::Result<Vec<OpenInvite>> {
    let query = format!("SELECT * FROM invites WHERE {IS_OPEN} ORDER BY id");
    let mut query = db.prepare(&query)?;
    let invites = query.query_map(named_params! {":now": now}, open_invite)?;
    invites.collect()
}

fn open_invite(row: &Row) -> rusqlite::Result<OpenInvite> {
    let hash: String = row.get("hash")?;
    Ok(OpenInvite {
        // Enough to tell invites apart, and useless for joining
        id: hash.chars().take(12).collect(),
        name: row.get("name")?,
        ip: parsed(row, "ip")?,
        expires_at: row.get("expires_at")?,
    })
}

/// A column with something that is stored as text
fn parsed<T: FromStr<Err: Error + Send + Sync + 'static>>(
    row: &Row,
    column: &str,
) -> rusqlite::Result<T> {
    let text: String = row.get(column)?;
    text.parse().map_err(|e| unreadable(row, column, e))
}

fn from_json<T: DeserializeOwned>(row: &Row, column: &str) -> rusqlite::Result<T> {
    let text: String = row.get(column)?;
    serde_json::from_str(&text).map_err(|e| unreadable(row, column, e))
}

fn unreadable(
    row: &Row,
    column: &str,
    error: impl Error + Send + Sync + 'static,
) -> rusqlite::Error {
    match row.as_ref().column_index(column) {
        Ok(i) => rusqlite::Error::FromSqlConversionFailure(i, Type::Text, Box::new(error)),
        Err(e) => e,
    }
}

fn to_json(value: &impl Serialize) -> rusqlite::Result<String> {
    let bad = |e| rusqlite::Error::ToSqlConversionFailure(Box::new(e));
    serde_json::to_string(value).map_err(bad)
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
pub mod tests {
    use super::*;
    use crate::files::tests::Folder;

    const DAY: Time = 24 * 3600;
    const FIRST_IP: Ipv4Addr = Ipv4Addr::new(100, 64, 1, 1);

    pub fn store(folder: &Folder) -> Store {
        Store::open(&folder.0.join("hub.db")).unwrap()
    }

    pub fn invite(store: &mut Store, name: &str, now: Time) -> InviteSecret {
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
        assert!(again.is_member(&[1; 32].into()).unwrap());
        assert_eq!(again.members().unwrap(), [(member, None)]);
        assert_eq!(again.invites(0).unwrap(), first.invites(0).unwrap());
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
        assert_eq!(store.members().unwrap().len(), 1);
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
        assert_eq!(store.members().unwrap(), [(old.clone(), Some(7))]);
        assert_eq!(store.remove(&old.key).unwrap(), old);
        assert!(matches!(store.remove(&old.key), Err(Refused::NotFound)));

        let secret = invite(&mut store, "phone", 0);
        let new = store.join(&secret, old.key, 0).unwrap();
        assert_ne!(new.ip, old.ip);
        assert_eq!(store.members().unwrap(), [(new, None)]);
    }

    #[test]
    fn open_invites_can_be_cancelled() {
        let folder = Folder::new();
        let mut store = store(&folder);
        let secret = invite(&mut store, "phone", 0);
        let id = store.invites(0).unwrap()[0].id.clone();
        assert_eq!(store.cancel(&id, 0).unwrap().name, "phone");
        assert!(store.invites(0).unwrap().is_empty());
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
        let names = |store: &Store| -> String {
            let names = "SELECT group_concat(name, ' ' ORDER BY id) FROM invites";
            store.db.query_row(names, [], |row| row.get(0)).unwrap()
        };
        assert_eq!(names(&store), "phone laptop");
        invite(&mut store, "nas", 8 * DAY);
        assert_eq!(names(&store), "laptop nas");
    }

    #[test]
    fn a_change_that_cannot_be_saved_does_not_happen() {
        let folder = Folder::new();
        let mut store = store(&folder);
        let secret = invite(&mut store, "phone", 0);
        // Fails after the invite was marked as used
        let full = "CREATE TRIGGER full BEFORE INSERT ON members
            BEGIN SELECT RAISE(ABORT, 'full'); END";
        store.db.execute_batch(full).unwrap();
        let error = store.join(&secret, [1; 32].into(), 0).unwrap_err();
        assert!(matches!(error, Refused::Storage(_)));
        assert!(!store.is_member(&[1; 32].into()).unwrap());
        assert_eq!(store.invites(0).unwrap().len(), 1);

        store.db.execute_batch("DROP TRIGGER full").unwrap();
        store.db.pragma_update(None, "query_only", true).unwrap();
        let error = store.join(&secret, [1; 32].into(), 0).unwrap_err();
        assert!(matches!(error, Refused::Storage(_)));
        store.db.pragma_update(None, "query_only", false).unwrap();
        store.join(&secret, [1; 32].into(), 0).unwrap();
    }

    #[test]
    fn a_damaged_row_is_an_error_and_not_a_stranger() {
        let folder = Folder::new();
        let mut store = store(&folder);
        let secret = invite(&mut store, "phone", 0);
        let key = [1; 32].into();
        store.join(&secret, key, 0).unwrap();
        let damage = "UPDATE members SET ip = 'x'";
        store.db.execute(damage, []).unwrap();
        assert!(matches!(store.is_member(&key), Err(Refused::Storage(_))));
        assert!(matches!(store.members(), Err(Refused::Storage(_))));
    }

    #[test]
    fn the_secret_is_not_saved() {
        let folder = Folder::new();
        let secret = String::from(invite(&mut store(&folder), "phone", 0));
        let content = std::fs::read(folder.0.join("hub.db")).unwrap();
        let content = String::from_utf8_lossy(&content);
        assert!(content.contains("phone") && !content.contains(&secret));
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
        let alone = overrides(serde_json::json!({"top_level_domain": "home"}));
        let error = first.set_overrides(&phone.key, alone).unwrap_err();
        assert!(error.to_string().contains("the same for all"), "{error}");
        let error = first.set_overrides(&[9; 32].into(), Overrides::new());
        assert!(matches!(error, Err(Refused::NotFound)));

        // Fine alone, but not with what the phone does differently
        let settings = |idle_bytes_per_sec| Settings {
            upgrade_bytes_per_sec: 500,
            idle_bytes_per_sec,
            ..Default::default()
        };
        let error = first.set_settings(settings(300)).unwrap_err().to_string();
        assert!(error.contains("idle_bytes_per_sec of phone"), "{error}");
        first.set_settings(settings(150)).unwrap();

        let again = store(&folder);
        let phone = again.member(&phone.key).unwrap().unwrap();
        let used = again.settings_of(&phone).unwrap();
        assert_eq!(
            (used.idle_bytes_per_sec, used.upgrade_bytes_per_sec),
            (150, 200)
        );
    }

    #[test]
    fn addresses_stay_inside_the_mesh() {
        assert_eq!(after(FIRST_IP), Ipv4Addr::new(100, 64, 1, 2));
        let last = Ipv4Addr::new(100, 64, 1, 254);
        assert_eq!(after(last), Ipv4Addr::new(100, 64, 2, 1));
        let folder = Folder::new();
        let mut store = store(&folder);
        let end = after(Ipv4Addr::new(100, 127, 255, 254)).to_string();
        store
            .db
            .execute("UPDATE hub SET next_ip = ?1", [end])
            .unwrap();
        let secret = InviteSecret::generate().unwrap();
        let error = store.invite("phone", &secret, 0, 1).unwrap_err();
        assert!(matches!(error, Refused::NoAddress));
    }
}

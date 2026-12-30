//! What members offer, and what the admin chose

use meshy_core::keys::PublicKey;
use meshy_core::services::{
    Config, Offer, Offers, RuleChoice, ServiceName, ServiceReport, MAX_CONTACT,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use tracing::warn;

use super::{from_json, parsed, to_json, Refused, Store};

/// A service that a member offers, or did when it was chosen
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub member: PublicKey,
    pub name: ServiceName,
    /// `None` if it doesn't offer it any more
    pub offer: Option<Offer>,
    pub enabled: bool,
    /// Where it differs from the defaults
    pub config: Config,
    pub rules: RuleChoice,
    /// Nothing until it was ready since it was turned on
    pub contact: Option<Value>,
}

impl Entry {
    /// What it offers, if the admin wants it
    pub fn wanted(&self) -> Option<&Offer> {
        self.offer.as_ref().filter(|_| self.enabled)
    }
}

impl Store {
    /// Replaces what the member offered before. What was chosen stays, also for services that
    /// it doesn't offer any more, as they may come back.
    pub fn set_offers(&mut self, key: &PublicKey, offers: &Offers) -> Result<(), Refused> {
        offers.check().map_err(Refused::BadService)?;
        self.change(|db| {
            let member = member_id(db, key)?.ok_or(Refused::NotFound)?;
            let id = "UPDATE members SET offers_id = ?1 WHERE id = ?2";
            db.execute(id, params![offers.id, member])?;
            let old = "UPDATE services SET offer = NULL WHERE member = ?1";
            db.execute(old, [member])?;
            for offer in &offers.services {
                db.execute(
                    "INSERT INTO services (member, name, offer, enabled, config, rules)
                     VALUES (?1, ?2, ?3, FALSE, '{}', '{}')
                     ON CONFLICT DO UPDATE SET offer = excluded.offer",
                    params![member, offer.name.to_string(), to_json(offer)?],
                )?;
            }
            Ok(())
        })
    }

    /// Nothing if some of them can't be read, so that the member sends them again
    pub fn offers_id(&self, key: &PublicKey) -> Result<Option<String>, Refused> {
        let Some(member) = member_id(&self.db, key)? else {
            return Ok(None);
        };
        let query = "SELECT offer FROM services WHERE member = ?1 AND offer IS NOT NULL";
        let mut query = self.db.prepare(query)?;
        let offers = query.query_map([member], |row| row.get::<_, String>(0))?;
        for offer in offers {
            if read_offer(&offer?).is_none() {
                return Ok(None);
            }
        }
        let id = "SELECT offers_id FROM members WHERE id = ?1";
        Ok(self.db.query_row(id, [member], |row| row.get(0))?)
    }

    /// In the order members joined
    pub fn services(&self) -> Result<Vec<Entry>, Refused> {
        Ok(services(&self.db)?)
    }

    /// Remembers how services can be reached. Only the hub needs to hear about it if nothing
    /// is different, as every change makes all members load the network again.
    pub fn set_contacts(
        &mut self,
        key: &PublicKey,
        reports: &[ServiceReport],
    ) -> Result<(), Refused> {
        let mut contacts = vec![];
        for report in reports {
            if let Some(contact) = &report.contact {
                let text = contact.to_string();
                if text.len() > MAX_CONTACT {
                    let problem = format!("the contact of {} is too long", report.name);
                    return Err(Refused::BadService(problem));
                }
                contacts.push((report.name.to_string(), text));
            }
        }
        if contacts.is_empty() {
            return Ok(());
        }
        self.change(|db| {
            let member = member_id(db, key)?.ok_or(Refused::NotFound)?;
            for (name, contact) in &contacts {
                // It may not know yet that it's off
                db.execute(
                    "UPDATE services SET contact = ?1
                     WHERE member = ?2 AND name = ?3 AND enabled AND contact IS NOT ?1",
                    params![contact, member, name],
                )?;
            }
            Ok(())
        })
    }

    /// Returns who had to stop, because only one device can do it
    pub fn choose_service(
        &mut self,
        key: &PublicKey,
        name: &ServiceName,
        enabled: bool,
        config: Config,
        rules: RuleChoice,
    ) -> Result<Vec<PublicKey>, Refused> {
        self.change(|db| {
            let member = member_id(db, key)?.ok_or(Refused::NotFound)?;
            let mut all = services(db)?;
            all.retain(|e| e.name == *name);
            let own = all.iter().find(|e| e.member == *key);
            let Some(offer) = own.and_then(|e| e.offer.as_ref()) else {
                if enabled {
                    return Err(Refused::NotOffered(name.clone()));
                }
                // Its options aren't known, so only this can change
                let off = "UPDATE services SET enabled = FALSE, contact = NULL
                           WHERE member = ?1 AND name = ?2";
                db.execute(off, params![member, name.to_string()])?;
                return Ok(vec![]);
            };
            let config = offer.choose(config).map_err(Refused::BadService)?;
            let complete = rules.complete(offer.rules);
            complete.check().map_err(Refused::BadService)?;
            let others = all.iter().filter(|e| e.enabled && e.member != *key);
            let mut others: Vec<_> = others.map(|e| e.member).collect();
            if !(enabled && offer.is_single) {
                others.clear();
            }
            if !others.is_empty() {
                let off = "UPDATE services SET enabled = FALSE, contact = NULL WHERE name = ?1";
                db.execute(off, [name.to_string()])?;
            }
            db.execute(
                "UPDATE services SET enabled = ?1, config = ?2, rules = ?3,
                                     contact = iif(?1, contact, NULL)
                 WHERE member = ?4 AND name = ?5",
                params![
                    enabled,
                    to_json(&config)?,
                    to_json(&rules)?,
                    member,
                    name.to_string()
                ],
            )?;
            Ok(others)
        })
    }
}

fn services(db: &Connection) -> rusqlite::Result<Vec<Entry>> {
    let mut query = db.prepare(
        "SELECT key, services.name, offer, enabled, config, rules, contact FROM services
         JOIN members ON members.id = member ORDER BY member, services.name",
    )?;
    let entries = query.query_map([], |row| {
        let offer: Option<String> = row.get("offer")?;
        let contact: Option<String> = row.get("contact")?;
        Ok(Entry {
            member: parsed(row, "key")?,
            name: parsed(row, "name")?,
            offer: offer.and_then(|text| read_offer(&text)),
            enabled: row.get("enabled")?,
            config: from_json(row, "config")?,
            rules: from_json(row, "rules")?,
            contact: contact.and_then(|text| serde_json::from_str(&text).ok()),
        })
    })?;
    entries.collect()
}

/// `None` if an older hub described offers differently. That must not keep the whole network
/// from working.
fn read_offer(text: &str) -> Option<Offer> {
    let read = serde_json::from_str(text);
    let read = read.inspect_err(|error| warn!(%error, "can't read an old offer"));
    read.ok()
}

fn member_id(db: &Connection, key: &PublicKey) -> rusqlite::Result<Option<i64>> {
    let query = "SELECT id FROM members WHERE key = ?1";
    db.query_row(query, [key.to_string()], |row| row.get(0))
        .optional()
}

#[cfg(test)]
mod tests {
    use super::super::tests::{invite, store};
    use super::*;
    use crate::files::tests::Folder;
    use serde_json::json;

    fn logs() -> ServiceName {
        "logs".parse().unwrap()
    }

    fn choose(
        store: &mut Store,
        key: &PublicKey,
        on: bool,
        config: Config,
    ) -> Result<Vec<PublicKey>, Refused> {
        store.choose_service(key, &logs(), on, config, RuleChoice::default())
    }

    fn offers(max: u32) -> Offers {
        let option = json!({"name": "max_gb", "label": "Storage", "kind": "number",
                            "min": 1, "max": max, "default": 10});
        let logs = json!({"name": "logs", "title": "Logs", "is_single": true, "options": [option]});
        serde_json::from_value(json!({"id": format!("up to {max}"), "services": [logs]})).unwrap()
    }

    fn nothing() -> Offers {
        serde_json::from_value(json!({"id": "nothing", "services": []})).unwrap()
    }

    fn config(max_gb: u32) -> Config {
        [("max_gb".to_owned(), json!(max_gb))].into_iter().collect()
    }

    /// Members with the keys 1 and 2, which both offer to collect logs
    fn two(folder: &Folder) -> (Store, PublicKey, PublicKey) {
        let mut store = store(folder);
        for (name, key) in [("laptop", 1), ("server", 2)] {
            let secret = invite(&mut store, name, 0);
            store.join(&secret, [key; 32].into(), 0).unwrap();
            store.set_offers(&[key; 32].into(), &offers(100)).unwrap();
        }
        (store, [1; 32].into(), [2; 32].into())
    }

    fn enabled(store: &Store) -> Vec<PublicKey> {
        let all = store.services().unwrap().into_iter();
        all.filter(|e| e.enabled).map(|e| e.member).collect()
    }

    #[test]
    fn offers_are_off_until_chosen_and_survive_a_restart() {
        let folder = Folder::new();
        let (mut first, laptop, server) = two(&folder);
        assert_eq!(enabled(&first), []);
        choose(&mut first, &server, true, config(20)).unwrap();

        let again = store(&folder);
        assert_eq!(again.offers_id(&laptop).unwrap().unwrap(), "up to 100");
        assert_eq!(again.offers_id(&[9; 32].into()).unwrap(), None);
        let all = again.services().unwrap();
        assert_eq!(all, first.services().unwrap());
        assert_eq!((all[0].member, all[0].wanted()), (laptop, None));
        assert_eq!(all[1].config, config(20));
        assert_eq!(all[1].wanted(), Some(&offers(100).services[0]));
    }

    #[test]
    fn only_one_device_collects_logs() {
        let folder = Folder::new();
        let (mut store, laptop, server) = two(&folder);
        let mut turn = |key: &PublicKey, on| {
            let others = choose(&mut store, key, on, config(20)).unwrap();
            (others, enabled(&store))
        };
        assert_eq!(turn(&laptop, true), (vec![], vec![laptop]));
        assert_eq!(turn(&laptop, true), (vec![], vec![laptop]));
        // Preparing another one doesn't move it yet
        assert_eq!(turn(&server, false), (vec![], vec![laptop]));
        assert_eq!(turn(&server, true), (vec![laptop], vec![server]));
        assert_eq!(turn(&server, false), (vec![], vec![]));
        assert_eq!(store.services().unwrap()[0].config, config(20));
    }

    #[test]
    fn a_choice_waits_until_it_is_offered_again() {
        let folder = Folder::new();
        let (mut store, laptop, _) = two(&folder);
        choose(&mut store, &laptop, true, config(50)).unwrap();
        store.set_offers(&laptop, &nothing()).unwrap();
        let gone = store.services().unwrap().remove(0);
        assert_eq!((gone.enabled, gone.wanted()), (true, None));
        let error = choose(&mut store, &laptop, true, Config::new());
        assert!(matches!(error, Err(Refused::NotOffered(_))));

        store.set_offers(&laptop, &offers(20)).unwrap();
        let back = store.services().unwrap().remove(0);
        assert_eq!(back.wanted(), Some(&offers(20).services[0]));
        assert_eq!(back.config, config(50));

        store.set_offers(&laptop, &nothing()).unwrap();
        let off = choose(&mut store, &laptop, false, Config::new());
        assert_eq!(off.unwrap(), []);
        let off = store.services().unwrap().remove(0);
        assert_eq!((off.enabled, off.config), (false, config(50)));
    }

    #[test]
    fn nonsense_changes_nothing() {
        let folder = Folder::new();
        let (mut store, laptop, server) = two(&folder);
        choose(&mut store, &laptop, true, config(20)).unwrap();
        let before = store.services().unwrap();

        let error = choose(&mut store, &server, true, config(101));
        assert!(matches!(error, Err(Refused::BadService(_))));
        let error = choose(&mut store, &[9; 32].into(), true, config(1));
        assert!(matches!(error, Err(Refused::NotFound)));
        let error = store.set_offers(&[9; 32].into(), &offers(1));
        assert!(
            matches!(error, Err(Refused::BadService(_))),
            "10 is above 1"
        );
        let error = store.set_offers(&[9; 32].into(), &offers(20));
        assert!(matches!(error, Err(Refused::NotFound)));
        assert_eq!(store.services().unwrap(), before);
    }

    #[test]
    fn contacts_last_until_it_is_turned_off() {
        let folder = Folder::new();
        let (mut store, laptop, server) = two(&folder);
        let ready = |port: Value| -> Vec<ServiceReport> {
            let report = json!([{"name": "logs", "state": "running", "config_id": "",
                                 "problem": null, "contact": port}]);
            serde_json::from_value(report).unwrap()
        };
        let contacts = |store: &Store| {
            let all = store.services().unwrap().into_iter();
            all.map(|e| e.contact).collect::<Vec<_>>()
        };
        store.set_contacts(&laptop, &ready(json!(1))).unwrap();
        assert_eq!(contacts(&store), [None, None], "it's off");

        choose(&mut store, &laptop, true, config(20)).unwrap();
        store.set_contacts(&laptop, &ready(json!(1))).unwrap();
        // It may be restarting, but probably comes back at the same place
        store.set_contacts(&laptop, &ready(Value::Null)).unwrap();
        choose(&mut store, &laptop, true, config(30)).unwrap();
        assert_eq!(contacts(&store), [Some(json!(1)), None]);

        choose(&mut store, &server, true, config(20)).unwrap();
        assert_eq!(contacts(&store), [None, None], "moved");
        store.set_contacts(&server, &ready(json!(2))).unwrap();
        choose(&mut store, &server, false, config(20)).unwrap();
        assert_eq!(contacts(&store), [None, None]);

        let long = ready(json!("a".repeat(MAX_CONTACT)));
        let error = store.set_contacts(&server, &long);
        assert!(matches!(error, Err(Refused::BadService(_))));
        let error = store.set_contacts(&[9; 32].into(), &ready(json!(1)));
        assert!(matches!(error, Err(Refused::NotFound)));
    }

    #[test]
    fn rules_are_kept_and_checked() {
        let folder = Folder::new();
        let (mut store, laptop, _) = two(&folder);
        let mut set = |stop_secs| {
            let rules = RuleChoice {
                stop_secs: Some(stop_secs),
                ..Default::default()
            };
            let result = store.choose_service(&laptop, &logs(), true, config(20), rules);
            (result, store.services().unwrap()[0].rules.stop_secs)
        };
        assert!(matches!(set(30), (Ok(_), Some(30))));
        assert!(matches!(set(0), (Err(Refused::BadService(_)), Some(30))));
    }

    #[test]
    fn unreadable_offers_count_as_none_and_go_with_the_member() {
        let folder = Folder::new();
        let (mut store, laptop, server) = two(&folder);
        let broken = "UPDATE services SET offer = '{}' WHERE member = 1";
        store.db.execute(broken, []).unwrap();
        assert_eq!(store.services().unwrap()[0].offer, None);
        assert_eq!(store.offers_id(&laptop).unwrap(), None);
        store.remove(&laptop).unwrap();
        let left = store.services().unwrap();
        assert_eq!(left.iter().map(|e| e.member).collect::<Vec<_>>(), [server]);
    }
}

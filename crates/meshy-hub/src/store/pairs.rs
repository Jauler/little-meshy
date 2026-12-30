//! When two members use a direct path, for those who differ from all others.

use meshy_core::config::{Direct, Pair};
use meshy_core::keys::PublicKey;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use super::{member, parsed, unreadable, Member, Refused, Store};

impl Store {
    /// Counts for both, whichever is named first
    pub fn set_direct(
        &mut self,
        devices: [PublicKey; 2],
        direct: Direct,
    ) -> Result<[Member; 2], Refused> {
        let [one, other] = devices;
        if one == other {
            return Err(Refused::SameDevice);
        }
        self.change(|db| {
            let one = member(db, &one)?.ok_or(Refused::NotFound)?;
            let other = member(db, &other)?.ok_or(Refused::NotFound)?;
            // The order of the keys doesn't matter, only that it's always the same
            let ids = "SELECT min(id), max(id) FROM members WHERE key IN (?1, ?2)";
            let keys = [&one, &other].map(|m| m.key.to_string());
            let ids: (i64, i64) = db.query_row(ids, keys, |row| Ok((row.get(0)?, row.get(1)?)))?;
            if direct == Direct::default() {
                db.execute("DELETE FROM pairs WHERE a = ?1 AND b = ?2", ids)?;
            } else {
                let set = "INSERT INTO pairs (a, b, direct) VALUES (?1, ?2, ?3)
                    ON CONFLICT DO UPDATE SET direct = excluded.direct";
                db.execute(set, params![ids.0, ids.1, json!(direct).as_str()])?;
            }
            Ok([one, other])
        })
    }
}

/// Only those who differ
pub fn pairs(db: &Connection) -> rusqlite::Result<Vec<Pair>> {
    let mut query = db.prepare(
        "SELECT a.key AS a, b.key AS b, direct FROM pairs
         JOIN members AS a ON a.id = pairs.a JOIN members AS b ON b.id = pairs.b",
    )?;
    let pairs = query.query_map([], |row| {
        let direct = serde_json::from_value(Value::String(row.get("direct")?));
        Ok(Pair {
            devices: [parsed(row, "a")?, parsed(row, "b")?],
            direct: direct.map_err(|e| unreadable(row, "direct", e))?,
        })
    })?;
    pairs.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::Folder;
    use crate::store::tests::{invite, store};

    fn join(store: &mut Store, name: &str, n: u8) -> PublicKey {
        let secret = invite(store, name, 0);
        store.join(&secret, [n; 32].into(), 0).unwrap().key
    }

    #[test]
    fn a_pair_is_the_same_from_both_ends() {
        let folder = Folder::new();
        let mut first = store(&folder);
        let (phone, laptop) = (join(&mut first, "phone", 2), join(&mut first, "laptop", 1));
        let all = |store: &Store| pairs(&store.db).unwrap();
        let pair = |direct| Pair {
            devices: [phone, laptop],
            direct,
        };
        let changed = first.set_direct([laptop, phone], Direct::Always).unwrap();
        assert_eq!(changed.map(|m| m.name), ["laptop", "phone"]);
        assert_eq!(all(&first), [pair(Direct::Always)]);
        first.set_direct([phone, laptop], Direct::Never).unwrap();
        assert_eq!(all(&store(&folder)), [pair(Direct::Never)]);
        first.set_direct([laptop, phone], Direct::Busy).unwrap();
        assert_eq!(all(&first), []);
    }

    #[test]
    fn pairs_need_two_members() {
        let folder = Folder::new();
        let mut store = store(&folder);
        let (phone, laptop) = (join(&mut store, "phone", 1), join(&mut store, "laptop", 2));
        let error = store.set_direct([phone, phone], Direct::Always);
        assert!(matches!(error, Err(Refused::SameDevice)));
        for devices in [[phone, [9; 32].into()], [[9; 32].into(), phone]] {
            let error = store.set_direct(devices, Direct::Always);
            assert!(matches!(error, Err(Refused::NotFound)));
        }

        store.set_direct([phone, laptop], Direct::Always).unwrap();
        store.remove(&laptop).unwrap();
        assert_eq!(pairs(&store.db).unwrap(), []);
    }

    #[test]
    fn an_unknown_mode_is_an_error() {
        let folder = Folder::new();
        let mut store = store(&folder);
        let (phone, laptop) = (join(&mut store, "phone", 1), join(&mut store, "laptop", 2));
        store.set_direct([phone, laptop], Direct::Always).unwrap();
        store
            .db
            .execute("UPDATE pairs SET direct = 'x'", [])
            .unwrap();
        assert!(pairs(&store.db).is_err());
    }
}

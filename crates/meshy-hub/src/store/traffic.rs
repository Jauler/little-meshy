//! What members exchange with each other, by the hour.

use std::collections::HashMap;
use std::iter;

use meshy_core::keys::PublicKey;
use meshy_core::traffic::{Bytes, PeerTraffic, Traffic};
use rusqlite::{named_params, params, Connection, OptionalExtension, Row, ToSql};
use serde::{Deserialize, Serialize};
use tracing::debug;

use super::{parsed, Refused, Store, Time};

const HOUR: Time = 3600;
/// How long the history is kept
pub const KEEP_HOURS: Time = 90 * 24;
const KEEP: Time = KEEP_HOURS * HOUR;
/// More than anyone transfers, and little enough to add up in SQLite's numbers
const MAX_BYTES: u64 = 1 << 50;

/// What went over each kind of path
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Paths {
    pub direct: Bytes,
    pub relayed: Bytes,
}

impl Paths {
    fn read(row: &Row) -> rusqlite::Result<Self> {
        let bytes = |sent, received| {
            Ok::<_, rusqlite::Error>(Bytes {
                sent: row.get(sent)?,
                received: row.get(received)?,
            })
        };
        Ok(Self {
            direct: bytes("direct_sent", "direct_received")?,
            relayed: bytes("relayed_sent", "relayed_received")?,
        })
    }

    /// `None` if any of it is lower than before
    fn since(self, before: Self) -> Option<Self> {
        Some(Self {
            direct: self.direct.since(before.direct)?,
            relayed: self.relayed.since(before.relayed)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DeviceTraffic {
    #[cfg_attr(test, ts(type = "string"))]
    pub key: PublicKey,
    #[serde(flatten)]
    pub paths: Paths,
    /// The highest speed, per second
    pub peak: Bytes,
}

impl DeviceTraffic {
    fn read(row: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            key: parsed(row, "key")?,
            paths: Paths::read(row)?,
            peak: Bytes {
                sent: row.get("peak_sent")?,
                received: row.get("peak_received")?,
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct History {
    /// When the first step begins
    #[cfg_attr(test, ts(type = "number"))]
    pub from: Time,
    /// Length of a step in seconds
    #[cfg_attr(test, ts(type = "number"))]
    pub step: Time,
    /// The last step isn't over yet
    pub steps: Vec<Paths>,
    /// All members, or the ones that a single member exchanged something with, as it sees it
    pub devices: Vec<DeviceTraffic>,
}

/// What a member exchanged with another one, as it saw it
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PairTraffic {
    #[cfg_attr(test, ts(type = "string"))]
    pub member: PublicKey,
    /// The other one
    #[serde(flatten)]
    pub peer: DeviceTraffic,
}

const SUMS: &str = "
    coalesce(sum(direct_sent), 0) AS direct_sent,
    coalesce(sum(direct_received), 0) AS direct_received,
    coalesce(sum(relayed_sent), 0) AS relayed_sent,
    coalesce(sum(relayed_received), 0) AS relayed_received,
    coalesce(max(peak_sent), 0) AS peak_sent,
    coalesce(max(peak_received), 0) AS peak_received";

impl Store {
    /// Adds what is new since the last report of this member
    pub fn add_traffic(
        &mut self,
        key: &PublicKey,
        traffic: &Traffic,
        now: Time,
    ) -> Result<(), Refused> {
        let of = |p: &PeerTraffic| [p.direct, p.relayed, p.peak];
        let mut numbers = traffic.peers.iter().flat_map(of);
        if numbers.any(|b| b.sent > MAX_BYTES || b.received > MAX_BYTES) {
            return Err(Refused::BadTraffic);
        }
        self.change(|db| {
            let ids = ids(db)?;
            let member = *ids.get(key).ok_or(Refused::NotFound)?;
            for peer in &traffic.peers {
                match ids.get(&peer.key) {
                    Some(id) if *id != member => add(db, member, *id, traffic.run, peer, now)?,
                    // It was removed, and this member doesn't know it yet
                    _ => debug!(peer = %peer.key, "ignoring traffic with someone else"),
                }
            }
            let old = "DELETE FROM traffic WHERE hour < ?1";
            db.execute(old, [now.saturating_sub(KEEP)])?;
            Ok(())
        })
    }

    /// The last `hours`, for one member or all. The current hour counts as a whole one.
    pub fn history(
        &self,
        member: Option<&PublicKey>,
        hours: Time,
        now: Time,
    ) -> Result<History, Refused> {
        let step = HOUR
            * match hours {
                0..=48 => 1,
                49..=336 => 6,
                _ => 24,
            };
        let count = (hours * HOUR).div_ceil(step).max(1);
        let to = now - now % HOUR + HOUR;
        let from = to.saturating_sub(count * step);

        let ids = ids(&self.db)?;
        let id = member.map(|m| ids.get(m).copied().ok_or(Refused::NotFound));
        let id = id.transpose()?;
        let range = "hour >= :from AND hour < :to AND (:id IS NULL OR member = :id)";
        let values = named_params! {":from": from, ":to": to, ":id": id};

        let query = format!(
            "SELECT (hour - :from) / :step AS step, {SUMS} FROM traffic WHERE {range} GROUP BY 1"
        );
        let mut query = self.db.prepare(&query)?;
        let with_step = [values, &[(":step", &step as &dyn ToSql)]].concat();
        let rows = query.query_map(&*with_step, |row| {
            Ok((row.get::<_, usize>("step")?, Paths::read(row)?))
        })?;
        let mut found = rows.collect::<Result<HashMap<_, _>, _>>()?;
        let steps = iter::successors(Some(0), |i| Some(i + 1)).map_while(|i: usize| {
            let is_inside = Time::try_from(i).is_ok_and(|i| i < count);
            is_inside.then(|| found.remove(&i).unwrap_or_default())
        });
        let steps = steps.collect();

        // The other side of each row if it's about a single member
        let device = if id.is_some() { "peer" } else { "member" };
        let query = format!(
            "SELECT key, {SUMS} FROM traffic JOIN members ON members.id = traffic.{device}
             WHERE {range} GROUP BY members.id ORDER BY members.id"
        );
        let mut query = self.db.prepare(&query)?;
        let devices = query.query_map(values, DeviceTraffic::read)?;
        let devices = devices.collect::<Result<_, _>>()?;
        Ok(History {
            from,
            step,
            steps,
            devices,
        })
    }

    /// What each two members exchanged in the last `hours`, counted like in the history
    pub fn pairs(&self, hours: Time, now: Time) -> Result<Vec<PairTraffic>, Refused> {
        let to = now - now % HOUR + HOUR;
        let query = format!(
            "SELECT m.key AS member_key, p.key AS key, {SUMS} FROM traffic
             JOIN members m ON m.id = traffic.member JOIN members p ON p.id = traffic.peer
             WHERE hour >= ?1 AND hour < ?2 GROUP BY m.id, p.id ORDER BY m.id, p.id"
        );
        let mut query = self.db.prepare(&query)?;
        let pairs = query.query_map([to.saturating_sub(hours * HOUR), to], |row| {
            Ok(PairTraffic {
                member: parsed(row, "member_key")?,
                peer: DeviceTraffic::read(row)?,
            })
        })?;
        Ok(pairs.collect::<Result<_, _>>()?)
    }
}

fn ids(db: &Connection) -> rusqlite::Result<HashMap<PublicKey, i64>> {
    let mut query = db.prepare("SELECT id, key FROM members")?;
    let ids = query.query_map([], |row| Ok((parsed(row, "key")?, row.get("id")?)))?;
    ids.collect()
}

fn add(
    db: &Connection,
    member: i64,
    peer: i64,
    run: u64,
    report: &PeerTraffic,
    now: Time,
) -> rusqlite::Result<()> {
    // As text, since a device may say any number
    let run = run.to_string();
    let (direct, relayed, peak) = (report.direct, report.relayed, report.peak);
    let total = Paths { direct, relayed };
    let last = "SELECT * FROM traffic_reported WHERE member = ?1 AND peer = ?2 AND run = ?3";
    let last = db
        .query_row(last, params![member, peer, run], Paths::read)
        .optional()?;
    // Lower totals of the same run started over too, because the peer had left in between
    let added = last.and_then(|last| total.since(last)).unwrap_or(total);
    if last != Some(total) {
        db.execute(
            "INSERT OR REPLACE INTO traffic_reported VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                member,
                peer,
                run,
                direct.sent,
                direct.received,
                relayed.sent,
                relayed.received,
            ],
        )?;
    }
    if added == Paths::default() && peak == Bytes::default() {
        return Ok(());
    }
    let Paths { direct, relayed } = added;
    db.execute(
        "INSERT INTO traffic VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO UPDATE SET
            direct_sent = direct_sent + excluded.direct_sent,
            direct_received = direct_received + excluded.direct_received,
            relayed_sent = relayed_sent + excluded.relayed_sent,
            relayed_received = relayed_received + excluded.relayed_received,
            peak_sent = max(peak_sent, excluded.peak_sent),
            peak_received = max(peak_received, excluded.peak_received)",
        params![
            now - now % HOUR,
            member,
            peer,
            direct.sent,
            direct.received,
            relayed.sent,
            relayed.received,
            peak.sent,
            peak.received,
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{invite, store};
    use super::*;
    use crate::files::tests::Folder;
    use meshy_core::status::Link;

    /// Some time inside an hour
    const NOW: Time = 1000 * HOUR + 600;

    fn bytes(sent: u64, received: u64) -> Bytes {
        Bytes { sent, received }
    }

    fn key(n: u8) -> PublicKey {
        [n; 32].into()
    }

    /// With members 1 to 3
    fn full_store(folder: &Folder) -> Store {
        let mut store = store(folder);
        for n in 1..=3 {
            let secret = invite(&mut store, &format!("n{n}"), 0);
            store.join(&secret, key(n), 0).unwrap();
        }
        store
    }

    fn report(run: u64, peers: &[(u8, Bytes, Bytes, Bytes)]) -> Traffic {
        let peer = |&(n, direct, relayed, peak): &_| PeerTraffic {
            key: key(n),
            link: Link::Direct,
            endpoint: None,
            direct,
            relayed,
            peak,
        };
        let peers = peers.iter().map(peer).collect();
        Traffic { run, peers }
    }

    /// Reports a direct path from member 1 to 2
    fn direct(store: &mut Store, run: u64, sent: u64, now: Time) {
        let none = Bytes::default();
        let report = report(run, &[(2, bytes(sent, 0), none, none)]);
        store.add_traffic(&key(1), &report, now).unwrap();
    }

    fn sent(store: &Store, hours: Time, now: Time) -> Vec<u64> {
        let history = store.history(Some(&key(1)), hours, now).unwrap();
        history.steps.iter().map(|s| s.direct.sent).collect()
    }

    #[test]
    fn only_what_is_new_is_added() {
        let folder = Folder::new();
        let mut first = full_store(&folder);
        direct(&mut first, 7, 100, NOW);
        direct(&mut first, 7, 100, NOW);
        assert_eq!(sent(&first, 1, NOW), [100], "repeated");
        direct(&mut first, 7, 150, NOW + HOUR);
        assert_eq!(sent(&first, 2, NOW + HOUR), [100, 50]);
        drop(first);

        let mut again = store(&folder);
        direct(&mut again, 7, 160, NOW + HOUR);
        assert_eq!(sent(&again, 2, NOW + HOUR), [100, 60], "the hub restarted");
        direct(&mut again, 8, 170, NOW + HOUR);
        assert_eq!(sent(&again, 1, NOW + HOUR), [230], "the device restarted");
        direct(&mut again, 8, 5, NOW + HOUR);
        assert_eq!(sent(&again, 1, NOW + HOUR), [235], "the peer came back");
    }

    #[test]
    fn everyone_has_an_own_view() {
        let folder = Folder::new();
        let mut store = full_store(&folder);
        let none = Bytes::default();
        let one = [
            (2, bytes(10, 20), bytes(1, 2), bytes(5, 6)),
            (3, none, bytes(3, 4), none),
        ];
        store.add_traffic(&key(1), &report(1, &one), NOW).unwrap();
        // The highest of two speeds counts
        let one = [(2, bytes(10, 20), bytes(1, 2), bytes(4, 9))];
        store.add_traffic(&key(1), &report(1, &one), NOW).unwrap();
        let two = [(1, bytes(20, 10), bytes(2, 1), none)];
        store.add_traffic(&key(2), &report(1, &two), NOW).unwrap();

        let device = |n, direct, relayed, peak| DeviceTraffic {
            key: key(n),
            paths: Paths { direct, relayed },
            peak,
        };
        let own = store.history(Some(&key(1)), 1, NOW).unwrap();
        assert_eq!(
            own.devices,
            [
                device(2, bytes(10, 20), bytes(1, 2), bytes(5, 9)),
                device(3, none, bytes(3, 4), none),
            ]
        );
        assert_eq!(own.steps[0].relayed, bytes(4, 6));
        let all = store.history(None, 1, NOW).unwrap();
        assert_eq!(
            all.devices,
            [
                device(1, bytes(10, 20), bytes(4, 6), bytes(5, 9)),
                device(2, bytes(20, 10), bytes(2, 1), none),
            ]
        );
        assert_eq!(all.steps[0].direct, bytes(30, 30));
        let pairs = store.pairs(1, NOW).unwrap();
        let pairs: Vec<_> = pairs.into_iter().map(|p| (p.member, p.peer)).collect();
        assert_eq!(
            pairs,
            [
                (key(1), own.devices[0].clone()),
                (key(1), own.devices[1].clone()),
                (key(2), device(1, bytes(20, 10), bytes(2, 1), none)),
            ]
        );
        assert_eq!(store.pairs(1, NOW + HOUR).unwrap(), []);
        assert_eq!(store.pairs(2, NOW + HOUR).unwrap().len(), 3);
        let error = store.history(Some(&key(9)), 1, NOW);
        assert!(matches!(error, Err(Refused::NotFound)));
    }

    #[test]
    fn long_times_have_longer_steps() {
        let folder = Folder::new();
        let mut store = full_store(&folder);
        for hour in 0..200 {
            direct(&mut store, 1, hour + 1, NOW + hour * HOUR);
        }
        let last = NOW + 199 * HOUR;
        for (hours, count, step, each) in [(24, 24, 1, 1), (168, 28, 6, 6), (720, 30, 24, 24)] {
            let history = store.history(None, hours, last).unwrap();
            assert_eq!((history.steps.len(), history.step), (count, step * HOUR));
            assert_eq!(history.from + hours * HOUR, last - 600 + HOUR);
            assert_eq!(history.steps[count - 1].direct.sent, each);
        }
        // There's nothing before 1970
        assert_eq!(store.history(None, 24, 600).unwrap().from, 0);
    }

    #[test]
    fn old_hours_and_removed_members_are_forgotten() {
        let folder = Folder::new();
        let mut store = full_store(&folder);
        let rows = |store: &Store| -> (u64, u64) {
            let count = "SELECT (SELECT count(*) FROM traffic),
                (SELECT count(*) FROM traffic_reported)";
            let row = |row: &Row| Ok((row.get(0)?, row.get(1)?));
            store.db.query_row(count, [], row).unwrap()
        };
        direct(&mut store, 1, 1, NOW);
        direct(&mut store, 1, 1, NOW + HOUR);
        assert_eq!(rows(&store), (1, 1), "nothing for a quiet hour");
        direct(&mut store, 1, 2, NOW + KEEP - HOUR);
        assert_eq!(rows(&store), (2, 1));
        direct(&mut store, 1, 3, NOW + KEEP + HOUR);
        assert_eq!(rows(&store), (2, 1));

        store.remove(&key(2)).unwrap();
        assert_eq!(rows(&store), (0, 0));
        direct(&mut store, 1, 4, NOW + KEEP);
        assert_eq!(rows(&store), (0, 0), "with someone who is gone");
    }

    #[test]
    fn nonsense_is_not_added() {
        let folder = Folder::new();
        let mut store = full_store(&folder);
        let (none, much) = (Bytes::default(), bytes(0, u64::MAX));
        for bad in [
            (2, much, none, none),
            (2, none, much, none),
            (2, none, none, much),
        ] {
            let error = store.add_traffic(&key(1), &report(1, &[bad]), NOW);
            assert!(matches!(error, Err(Refused::BadTraffic)));
        }
        let itself = report(1, &[(1, bytes(1, 1), none, none)]);
        store.add_traffic(&key(1), &itself, NOW).unwrap();
        let error = store.add_traffic(&key(9), &itself, NOW);
        assert!(matches!(error, Err(Refused::NotFound)));
        assert!(store.history(None, 1, NOW).unwrap().devices.is_empty());
        // Any number is fine for the run
        direct(&mut store, u64::MAX, 5, NOW);
        assert_eq!(sent(&store, 1, NOW), [5]);
    }
}

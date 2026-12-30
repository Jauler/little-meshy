//! Opening the database, and its schema. What the rows mean is up to those who use it,
//! such as [`Store`](crate::store::Store).

use std::path::Path;

use rusqlite::Connection;
use tracing::{debug, info};

use crate::files::{self, FileError};

/// Each entry brings the database to the next version. Never change one that was released,
/// add another instead.
const SCHEMA: &[&str] = &[
    "
    -- Always a single row
    CREATE TABLE hub (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        next_ip TEXT NOT NULL,
        settings TEXT NOT NULL
    ) STRICT;
    INSERT INTO hub VALUES (1, '100.64.1.1', '{}');

    CREATE TABLE members (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL UNIQUE,
        ip TEXT NOT NULL UNIQUE,
        key TEXT NOT NULL UNIQUE,
        joined_at INTEGER NOT NULL,
        overrides TEXT NOT NULL
    ) STRICT;

    CREATE TABLE invites (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        ip TEXT NOT NULL UNIQUE,
        hash TEXT NOT NULL UNIQUE,
        expires_at INTEGER NOT NULL,
        used INTEGER NOT NULL
    ) STRICT;
",
    "
    -- What members exchanged, by the hour, each as it saw it. Hours without anything are
    -- missing. Times are in seconds since 1970, speeds are per second.
    CREATE TABLE traffic (
        hour INTEGER NOT NULL,
        member INTEGER NOT NULL REFERENCES members (id) ON DELETE CASCADE,
        peer INTEGER NOT NULL REFERENCES members (id) ON DELETE CASCADE,
        direct_sent INTEGER NOT NULL,
        direct_received INTEGER NOT NULL,
        relayed_sent INTEGER NOT NULL,
        relayed_received INTEGER NOT NULL,
        peak_sent INTEGER NOT NULL,
        peak_received INTEGER NOT NULL,
        PRIMARY KEY (hour, member, peer)
    ) STRICT, WITHOUT ROWID;

    -- The totals each member reported last, to add only what is new
    CREATE TABLE traffic_reported (
        member INTEGER NOT NULL REFERENCES members (id) ON DELETE CASCADE,
        peer INTEGER NOT NULL REFERENCES members (id) ON DELETE CASCADE,
        run TEXT NOT NULL,
        direct_sent INTEGER NOT NULL,
        direct_received INTEGER NOT NULL,
        relayed_sent INTEGER NOT NULL,
        relayed_received INTEGER NOT NULL,
        PRIMARY KEY (member, peer)
    ) STRICT, WITHOUT ROWID;
",
    "
    -- When two members use a direct path, for those who differ from all others. `a` is
    -- the lower one, so that there is only one row for both.
    CREATE TABLE pairs (
        a INTEGER NOT NULL REFERENCES members (id) ON DELETE CASCADE,
        b INTEGER NOT NULL REFERENCES members (id) ON DELETE CASCADE,
        direct TEXT NOT NULL,
        PRIMARY KEY (a, b),
        CHECK (a < b)
    ) STRICT, WITHOUT ROWID;

    -- It replaces a setting of devices, which would be refused as unknown now
    UPDATE hub SET settings = json_remove(settings, '$.direct');
    UPDATE members SET overrides = json_remove(overrides, '$.direct');
",
    "
    -- What members offer, and what the admin chose. An offer is NULL when the member doesn't
    -- make it any more, so that the choice is still there when it comes back.
    CREATE TABLE services (
        member INTEGER NOT NULL REFERENCES members (id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        offer TEXT,
        enabled INTEGER NOT NULL,
        config TEXT NOT NULL,
        rules TEXT NOT NULL,
        -- How others reach it. Kept, or it would be missing for a while after a restart.
        contact TEXT,
        PRIMARY KEY (member, name)
    ) STRICT, WITHOUT ROWID;

    -- To notice that a member offers something else now
    ALTER TABLE members ADD COLUMN offers_id TEXT;
",
    "
    -- Networks behind members. The number of one that is gone isn't used again.
    CREATE TABLE routes (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        network TEXT NOT NULL,
        gateway INTEGER NOT NULL REFERENCES members (id) ON DELETE CASCADE,
        -- Otherwise for those in route_devices, which may be none
        for_all INTEGER NOT NULL
    ) STRICT;

    CREATE TABLE route_devices (
        route INTEGER NOT NULL REFERENCES routes (id) ON DELETE CASCADE,
        member INTEGER NOT NULL REFERENCES members (id) ON DELETE CASCADE,
        PRIMARY KEY (route, member)
    ) STRICT, WITHOUT ROWID;

    -- Whether it can be a gateway, as it said last
    ALTER TABLE members ADD COLUMN can_route INTEGER NOT NULL DEFAULT FALSE;
",
];

/// Creates the database if there is none, and brings an older one up to date
pub fn open(path: &Path) -> Result<Connection, FileError> {
    // SQLite would let others read it
    files::create_private(path).map_err(|e| FileError::new(path, e))?;
    let mut db = Connection::open(path).map_err(|e| FileError::new(path, e))?;
    prepare(&mut db, SCHEMA).map_err(|e| FileError::new(path, e))?;
    Ok(db)
}

#[derive(Debug, thiserror::Error)]
enum Problem {
    #[error("it was made by a newer hub (version {found}, this one knows {known})")]
    Newer { found: usize, known: usize },
    #[error(transparent)]
    Database(#[from] rusqlite::Error),
}

fn prepare(db: &mut Connection, schema: &[&str]) -> Result<(), Problem> {
    // A change that was answered has to survive a power cut
    db.pragma_update(None, "synchronous", "EXTRA")?;
    // Replacing a table would otherwise delete the rows that refer to it. Has no effect
    // inside a transaction.
    db.pragma_update(None, "foreign_keys", false)?;
    upgrade(db, schema)?;
    db.pragma_update(None, "foreign_keys", true)?;
    Ok(())
}

/// All or nothing, so a failed upgrade leaves the database usable for the older hub
fn upgrade(db: &mut Connection, schema: &[&str]) -> Result<(), Problem> {
    let change = db.transaction()?;
    let found: usize = change.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let known = schema.len();
    let missing = schema.get(found..).ok_or(Problem::Newer { found, known })?;
    if missing.is_empty() {
        debug!(version = found, "the database is up to date");
        return Ok(());
    }
    for step in missing {
        change.execute_batch(step)?;
    }
    change.pragma_update(None, "user_version", known)?;
    change.commit()?;
    if found == 0 {
        info!(version = known, "created an empty database");
    } else {
        info!(from = found, to = known, "upgraded the database");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::Folder;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn version(db: &Connection) -> usize {
        db.pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    }

    fn count(db: &Connection, table: &str) -> usize {
        let query = format!("SELECT count(*) FROM {table}");
        db.query_row(&query, [], |row| row.get(0)).unwrap()
    }

    #[test]
    fn it_is_private_and_opens_again() {
        let folder = Folder::new();
        let path = folder.0.join("state/hub.db");
        for _ in 0..2 {
            let db = open(&path).unwrap();
            assert_eq!(version(&db), SCHEMA.len());
            assert_eq!(count(&db, "hub"), 1);
        }
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
    }

    #[test]
    fn changes_are_safe_from_power_cuts() {
        let folder = Folder::new();
        let db = open(&folder.0.join("hub.db")).unwrap();
        let pragma = |name| db.pragma_query_value(None, name, |row| row.get::<_, i64>(0));
        // 3 is EXTRA
        assert_eq!(pragma("synchronous").unwrap(), 3);
        assert_eq!(pragma("foreign_keys").unwrap(), 1);
    }

    #[test]
    fn only_missing_steps_are_done_and_rows_stay() {
        let first = "CREATE TABLE a (id INTEGER PRIMARY KEY); INSERT INTO a VALUES (1);
            CREATE TABLE b (a INTEGER NOT NULL REFERENCES a ON DELETE CASCADE);
            INSERT INTO b VALUES (1);";
        // How SQLite replaces a table
        let second = "CREATE TABLE new (id INTEGER PRIMARY KEY, more TEXT);
            INSERT INTO new (id) SELECT id FROM a; DROP TABLE a; ALTER TABLE new RENAME TO a;";
        let mut db = Connection::open_in_memory().unwrap();
        prepare(&mut db, &[first]).unwrap();
        prepare(&mut db, &[first, second]).unwrap();
        prepare(&mut db, &[first, second]).unwrap();
        assert_eq!(version(&db), 2);
        assert_eq!((count(&db, "a"), count(&db, "b")), (1, 1));
        db.execute("DELETE FROM a", []).unwrap();
        assert_eq!(count(&db, "b"), 0);
    }

    #[test]
    fn the_setting_that_pairs_replaced_is_removed() {
        let mut db = Connection::open_in_memory().unwrap();
        prepare(&mut db, &SCHEMA[..2]).unwrap();
        db.execute_batch(
            r#"UPDATE hub SET settings = '{"direct":"always","poll_minutes":7}';
            INSERT INTO members VALUES (1, 'a', '1', 'k1', 0, '{"direct":"never"}'),
                (2, 'b', '2', 'k2', 0, '{"multicast":true}');"#,
        )
        .unwrap();
        prepare(&mut db, SCHEMA).unwrap();
        let text = |query| db.query_row(query, [], |row| row.get::<_, String>(0));
        let all = text("SELECT settings FROM hub").unwrap();
        assert_eq!(all, r#"{"poll_minutes":7}"#);
        let each = "SELECT group_concat(overrides, ' ' ORDER BY id) FROM members";
        assert_eq!(text(each).unwrap(), r#"{} {"multicast":true}"#);
    }

    #[test]
    fn a_failed_upgrade_changes_nothing() {
        let first = "CREATE TABLE a (id INTEGER PRIMARY KEY);";
        let mut db = Connection::open_in_memory().unwrap();
        prepare(&mut db, &[first]).unwrap();
        let bad = "INSERT INTO a VALUES (1); nonsense;";
        assert!(prepare(&mut db, &[first, bad]).is_err());
        assert_eq!((version(&db), count(&db, "a")), (1, 0));
    }

    #[test]
    fn a_newer_database_is_refused() {
        let folder = Folder::new();
        let path = folder.0.join("hub.db");
        let db = open(&path).unwrap();
        let newer = SCHEMA.len() + 1;
        db.pragma_update(None, "user_version", newer).unwrap();
        let error = open(&path).unwrap_err().to_string();
        assert!(error.contains("newer hub"), "{error}");
        assert_eq!(version(&db), newer);
    }

    #[test]
    fn a_damaged_file_is_not_replaced() {
        let folder = Folder::new();
        let path = folder.0.join("hub.db");
        for text in ["{}".to_owned(), "not a database\n".repeat(1000)] {
            fs::write(&path, &text).unwrap();
            assert!(open(&path).is_err(), "{} bytes", text.len());
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }
}

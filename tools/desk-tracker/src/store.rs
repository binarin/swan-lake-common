//! The event log: an append-only SQLite table. The daemon and the hooks each
//! open it themselves; WAL lets them write while `events` reads.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, TransactionBehavior, params};

use crate::event::Event;

/// How long a writer waits for another one. Hooks run in the background, so
/// a wait delays nothing but the event.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Schema versions, applied in order; `PRAGMA user_version` is the number
/// applied. Only append: a released step never changes.
const MIGRATIONS: &[&str] = &[r#"
    CREATE TABLE events (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        ts_ms INTEGER NOT NULL,
        recorded_ms INTEGER NOT NULL,
        kind TEXT NOT NULL,
        project TEXT,
        data TEXT,
        boot_id TEXT,
        monotonic_ms INTEGER
    );
    CREATE INDEX events_ts ON events (ts_ms);
    CREATE TRIGGER events_no_update BEFORE UPDATE ON events
        BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;
    CREATE TRIGGER events_no_delete BEFORE DELETE ON events
        BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;
"#];

/// An event as stored, with its row id.
#[derive(Debug, Clone, PartialEq)]
pub struct Stored {
    pub id: i64,
    pub event: Event,
}

pub struct Store {
    conn: Connection,
}

/// `$XDG_DATA_HOME/desk-tracker/events.sqlite`.
pub fn default_path() -> PathBuf {
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share")
        });
    data_home.join("desk-tracker").join("events.sqlite")
}

impl Store {
    /// Opens the log, creating it or bringing its schema up to date.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        Store::init(conn).with_context(|| format!("setting up {}", path.display()))
    }

    #[cfg(test)]
    pub fn in_memory() -> Store {
        Store::init(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn init(mut conn: Connection) -> Result<Store> {
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        migrate(&mut conn)?;
        Ok(Store { conn })
    }

    pub fn insert(&self, event: &Event) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO events (ts_ms, recorded_ms, kind, project, data, boot_id, monotonic_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                event.ts_ms,
                event.recorded_ms,
                event.kind,
                event.project,
                event.data.as_ref().map(|d| d.to_string()),
                event.boot_id,
                event.monotonic_ms,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Events with `since_ms <= ts_ms < until_ms`, in time order.
    pub fn events(&self, since_ms: i64, until_ms: i64) -> Result<Vec<Stored>> {
        let mut statement = self.conn.prepare(
            "SELECT id, ts_ms, recorded_ms, kind, project, data, boot_id, monotonic_ms
             FROM events WHERE ts_ms >= ?1 AND ts_ms < ?2 ORDER BY ts_ms, id",
        )?;
        let rows = statement.query_map(params![since_ms, until_ms], |row| {
            let data: Option<String> = row.get(5)?;
            Ok(Stored {
                id: row.get(0)?,
                event: Event {
                    ts_ms: row.get(1)?,
                    recorded_ms: row.get(2)?,
                    kind: row.get(3)?,
                    project: row.get(4)?,
                    data: data.map(|d| serde_json::from_str(&d).unwrap_or(d.into())),
                    boot_id: row.get(6)?,
                    monotonic_ms: row.get(7)?,
                },
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// Applies the schema steps the database lacks, in one transaction that
/// concurrent openers wait for. Returns the resulting version.
fn migrate(conn: &mut Connection) -> Result<usize> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let version = usize::try_from(version).unwrap_or(usize::MAX);
    if version > MIGRATIONS.len() {
        bail!(
            "schema version {version} is newer than this desk-tracker's {}",
            MIGRATIONS.len()
        );
    }
    for (i, step) in MIGRATIONS.iter().enumerate().skip(version) {
        tx.execute_batch(step)
            .with_context(|| format!("schema step {}", i + 1))?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
    }
    tx.commit()?;
    Ok(MIGRATIONS.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Kind, Stamp};
    use serde_json::json;

    fn stamp(wall_ms: i64) -> Stamp {
        Stamp {
            wall_ms,
            monotonic_ms: Some(wall_ms / 10),
            boot_id: Some("boot".into()),
        }
    }

    #[test]
    fn events_round_trip_in_time_order() {
        let store = Store::in_memory();
        let switch = Event::project(stamp(2_000), "swan-lake", Some(2));
        let idle = Event::idle_start(stamp(70_000), Duration::from_secs(60));
        let lock = Event::new(Kind::Lock, stamp(80_000)).with_data(json!({ "x": 1 }));
        store.insert(&switch).unwrap();
        store.insert(&lock).unwrap();
        store.insert(&idle).unwrap();
        let events: Vec<Event> = store
            .events(0, i64::MAX)
            .unwrap()
            .into_iter()
            .map(|s| s.event)
            .collect();
        assert_eq!(events, vec![switch.clone(), idle, lock]);
        let window = store.events(5_000, 80_000).unwrap();
        assert_eq!(window.len(), 1);
        assert_eq!(window[0].event.kind, "idle-start");
    }

    #[test]
    fn unknown_kinds_are_kept() {
        let store = Store::in_memory();
        let mut event = Event::new(Kind::Lock, stamp(1));
        event.kind = "screenshot".into();
        store.insert(&event).unwrap();
        assert_eq!(store.events(0, 2).unwrap()[0].event.kind, "screenshot");
    }

    #[test]
    fn events_cannot_be_changed_or_deleted() {
        let store = Store::in_memory();
        store.insert(&Event::new(Kind::Lock, stamp(1))).unwrap();
        assert!(
            store
                .conn
                .execute("UPDATE events SET kind = 'unlock'", [])
                .is_err()
        );
        assert!(store.conn.execute("DELETE FROM events", []).is_err());
        assert_eq!(store.events(0, 2).unwrap().len(), 1);
    }

    #[test]
    fn schema_is_created_once_and_reopened() {
        let dir = std::env::temp_dir().join(format!("desk-tracker-store-{}", std::process::id()));
        let path = dir.join("sub").join("events.sqlite");
        {
            let store = Store::open(&path).unwrap();
            store.insert(&Event::new(Kind::Suspend, stamp(1))).unwrap();
        }
        let store = Store::open(&path).unwrap();
        let version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, MIGRATIONS.len() as i64);
        let mode: String = store
            .conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        assert_eq!(store.events(0, 2).unwrap().len(), 1);
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_newer_schema_is_refused() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn.pragma_update(None, "user_version", MIGRATIONS.len() as i64 + 1)
            .unwrap();
        assert!(migrate(&mut conn).is_err());
    }

    #[test]
    fn migration_skips_applied_steps() {
        let mut conn = Connection::open_in_memory().unwrap();
        assert_eq!(migrate(&mut conn).unwrap(), MIGRATIONS.len());
        // Rerunning step 1 would fail: the table exists.
        assert_eq!(migrate(&mut conn).unwrap(), MIGRATIONS.len());
    }
}

//! `<AIQ_HOME>/aiq.db`: what aiq knows that is not tracker data (design §3,
//! §12), for every project, with ait's SQLite rules: WAL, a busy timeout,
//! every write in `BEGIN IMMEDIATE`, numbered migrations.

use crate::error::{AiqError, Result};
use crate::home;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

/// Numbered migrations. Never edit a released entry: append a new one.
/// `PRAGMA user_version` holds how many have been applied.
const MIGRATIONS: &[&str] = &[
    // 1: events, jobs, the gate cache, kv
    "
    CREATE TABLE events (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        at_ms INTEGER NOT NULL,
        project TEXT NOT NULL,
        issue TEXT,
        job INTEGER,
        kind TEXT NOT NULL,
        to_state TEXT NOT NULL,
        data TEXT NOT NULL DEFAULT '{}'
    );
    CREATE INDEX events_project_at ON events(project, at_ms);
    CREATE TABLE jobs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project TEXT NOT NULL,
        kind TEXT NOT NULL,
        issue TEXT,
        state TEXT NOT NULL,
        token TEXT NOT NULL,
        pid INTEGER,
        program TEXT,
        started INTEGER NOT NULL,
        ended INTEGER,
        log TEXT,
        data TEXT NOT NULL DEFAULT '{}'
    );
    CREATE INDEX jobs_project_state ON jobs(project, state);
    CREATE TABLE gates (
        project TEXT NOT NULL,
        tree TEXT NOT NULL,
        base_main TEXT NOT NULL,
        members TEXT NOT NULL,
        result TEXT NOT NULL,
        passed_keys TEXT NOT NULL,
        failed_tests TEXT NOT NULL,
        code INTEGER,
        seconds INTEGER NOT NULL,
        finished INTEGER NOT NULL,
        log TEXT,
        charged INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (project, tree)
    );
    CREATE TABLE kv (
        project TEXT NOT NULL,
        key TEXT NOT NULL,
        value TEXT NOT NULL,
        PRIMARY KEY (project, key)
    );
    ",
    // 2: worker jobs (S5): the ait session, the attempt, the exit code and
    // token usage
    "
    ALTER TABLE jobs ADD COLUMN session TEXT;
    ALTER TABLE jobs ADD COLUMN attempt INTEGER NOT NULL DEFAULT 1;
    ALTER TABLE jobs ADD COLUMN code INTEGER;
    ALTER TABLE jobs ADD COLUMN tokens_in INTEGER;
    ALTER TABLE jobs ADD COLUMN tokens_out INTEGER;
    ",
    // 3: telemetry (S8): a sample per minute from aiq run (machine rows
    // under project '*', one row per project), the owner's prices per
    // model, and chart markers.
    "
    CREATE TABLE samples (
        at_ms INTEGER NOT NULL,
        project TEXT NOT NULL,
        data TEXT NOT NULL DEFAULT '{}'
    );
    CREATE INDEX samples_project_at ON samples(project, at_ms);
    CREATE TABLE prices (
        model TEXT PRIMARY KEY,
        input_per_m REAL NOT NULL,
        output_per_m REAL NOT NULL,
        cache_read_per_m REAL NOT NULL DEFAULT 0,
        cache_write_per_m REAL NOT NULL DEFAULT 0
    );
    CREATE TABLE markers (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project TEXT NOT NULL,
        name TEXT NOT NULL,
        at_ms INTEGER NOT NULL,
        until_ms INTEGER
    );
    ",
    // 4: each test key once per project; a gate's passed_keys becomes
    // `{"ids":[...]}` ids into it (crate::passed)
    "
    CREATE TABLE test_keys (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project TEXT NOT NULL,
        key TEXT NOT NULL,
        UNIQUE(project, key)
    );
    ",
    // 5: every gate run with what it ran; `gates` keeps full results only
    // (crate::jobs::runs)
    "
    CREATE TABLE gate_runs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project TEXT NOT NULL,
        tree TEXT NOT NULL,
        base_main TEXT NOT NULL,
        members TEXT NOT NULL,
        scope TEXT NOT NULL,
        result TEXT NOT NULL,
        passed_keys TEXT NOT NULL,
        failed_tests TEXT NOT NULL,
        code INTEGER,
        seconds INTEGER NOT NULL,
        finished INTEGER NOT NULL,
        log TEXT,
        referee TEXT NOT NULL,
        holdout INTEGER NOT NULL DEFAULT 0,
        charged INTEGER NOT NULL DEFAULT 0,
        void INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX gate_runs_tree ON gate_runs(project, tree);
    INSERT INTO gate_runs(project, tree, base_main, members, scope, result, passed_keys,
                          failed_tests, code, seconds, finished, log, referee, charged)
        SELECT project, tree, base_main, members, 'full', result, '[]', failed_tests, code,
               seconds, finished, log, '', charged FROM gates ORDER BY finished;
    ",
];

fn dberr(e: rusqlite::Error) -> AiqError {
    let busy = matches!(
        e.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    );
    let err = AiqError::new(
        if busy { "BUSY" } else { "DB_ERROR" },
        format!("aiq.db: {e}"),
    );
    if busy { err.retryable() } else { err }
}

pub trait Db<T> {
    fn db(self) -> Result<T>;
}

impl<T> Db<T> for rusqlite::Result<T> {
    fn db(self) -> Result<T> {
        self.map_err(dberr)
    }
}

type Kept = HashMap<String, Rc<dyn Any>>;

thread_local! {
    /// Inside [`shared`]: `None` until the first open, then the connection.
    static SHARED: RefCell<Option<Option<Rc<Connection>>>> = const { RefCell::new(None) };
    /// Inside [`shared`]: what [`remember`] has worked out so far.
    static KEPT: RefCell<Option<Kept>> = const { RefCell::new(None) };
}

/// Runs `f` with one aiq.db connection for every [`open`] on this thread:
/// a dashboard read calls many helpers that each open aiq.db, and an open
/// (file, WAL, migration check) is the costly part on Windows. The
/// connection closes when `f` returns. Outside it every open is its own.
pub fn shared<T>(f: impl FnOnce() -> T) -> T {
    if SHARED.with(|s| s.borrow().is_some()) {
        return f();
    }
    struct Close;
    impl Drop for Close {
        fn drop(&mut self) {
            SHARED.with(|s| *s.borrow_mut() = None);
            KEPT.with(|k| *k.borrow_mut() = None);
        }
    }
    SHARED.with(|s| *s.borrow_mut() = Some(None));
    KEPT.with(|k| *k.borrow_mut() = Some(HashMap::new()));
    let _close = Close;
    f()
}

/// Inside [`shared`], `f`'s answer for `key` is worked out once and kept
/// until the scope ends (one dashboard read asks for some of the same
/// things for every window it shows). Outside it, `f` runs every time.
pub fn remember<T: Clone + 'static>(key: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let kept = KEPT.with(|k| {
        k.borrow()
            .as_ref()
            .map(|m| m.get(key).and_then(|v| v.downcast_ref::<T>().cloned()))
    });
    match kept {
        None => f(),
        Some(Some(v)) => Ok(v),
        Some(None) => {
            let v = f()?;
            KEPT.with(|k| {
                if let Some(m) = k.borrow_mut().as_mut() {
                    m.insert(key.to_string(), Rc::new(v.clone()));
                }
            });
            Ok(v)
        }
    }
}

/// Opens (creating if needed) and migrates `<AIQ_HOME>/aiq.db`; inside
/// [`shared`], the one connection of the scope.
pub fn open() -> Result<Rc<Connection>> {
    if let Some(c) = SHARED.with(|s| s.borrow().clone().flatten()) {
        return Ok(c);
    }
    let c = Rc::new(open_new()?);
    SHARED.with(|s| {
        if let Some(slot) = s.borrow_mut().as_mut() {
            *slot = Some(c.clone());
        }
    });
    Ok(c)
}

/// An empty aiq.db in memory, migrated, for unit tests.
#[cfg(test)]
pub fn memory() -> Result<Connection> {
    let c = Connection::open_in_memory().db()?;
    migrate(&c)?;
    Ok(c)
}

fn open_new() -> Result<Connection> {
    let path = home::dir()?.join("aiq.db");
    let conn = Connection::open(&path).db()?;
    conn.busy_timeout(Duration::from_secs(10)).db()?;
    let mut tries = 0;
    loop {
        match conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get::<_, String>(0)) {
            Ok(_) => break,
            Err(e) => {
                let e = dberr(e);
                if tries >= 50 || e.code != "BUSY" {
                    return Err(e);
                }
                tries += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    conn.execute_batch("PRAGMA synchronous = NORMAL;").db()?;
    migrate(&conn)?;
    Ok(conn)
}

fn version(c: &Connection) -> Result<usize> {
    let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).db()?;
    Ok(usize::try_from(v).unwrap_or(0))
}

/// aiq.db's schema: how many migrations this aiq applies.
pub fn schema() -> usize {
    MIGRATIONS.len() + test_extra()
}

/// Scenarios play "a newer aiq" with one debug build: `AIQ_TEST_SCHEMA_FILE`
/// names a file holding a count of no-op migrations to add. Read once per
/// process, so a process keeps the schema it started with. Release builds
/// never read it.
fn test_extra() -> usize {
    static EXTRA: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *EXTRA.get_or_init(|| {
        if !cfg!(debug_assertions) {
            return 0;
        }
        std::env::var_os("AIQ_TEST_SCHEMA_FILE")
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or(0)
    })
}

static NEWER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True once this process met an aiq.db newer than it knows: a long-lived
/// aiq then restarts on the installed exe instead of failing every pass.
pub fn newer_seen() -> bool {
    NEWER.load(std::sync::atomic::Ordering::Relaxed)
}

fn newer(v: usize, want: usize) -> AiqError {
    NEWER.store(true, std::sync::atomic::Ordering::Relaxed);
    AiqError::config(format!(
        "aiq.db schema {v} is newer than this aiq ({want}); update aiq"
    ))
}

fn migrate(conn: &Connection) -> Result<()> {
    let want = schema();
    let at = version(conn)?;
    if at == want {
        return Ok(());
    }
    if at > want {
        return Err(newer(at, want));
    }
    write(conn, |c| {
        let v = version(c)?;
        if v > want {
            return Err(newer(v, want));
        }
        for i in v..want {
            c.execute_batch(MIGRATIONS.get(i).copied().unwrap_or("SELECT 1;"))
                .db()?;
            c.execute_batch(&format!("PRAGMA user_version = {}", i + 1))
                .db()?;
        }
        Ok(())
    })
}

/// Runs `f` inside `BEGIN IMMEDIATE ... COMMIT`; rolls back on error.
pub fn write<T>(conn: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    conn.execute_batch("BEGIN IMMEDIATE").db()?;
    match f(conn) {
        Ok(v) => match conn.execute_batch("COMMIT") {
            Ok(()) => Ok(v),
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(dberr(e))
            }
        },
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

pub fn kv_get(c: &Connection, project: &str, key: &str) -> Result<Option<String>> {
    c.query_row(
        "SELECT value FROM kv WHERE project = ?1 AND key = ?2",
        params![project, key],
        |r| r.get(0),
    )
    .optional()
    .db()
}

pub fn kv_set(c: &Connection, project: &str, key: &str, value: &str) -> Result<()> {
    c.execute(
        "INSERT INTO kv(project, key, value) VALUES (?1, ?2, ?3)
         ON CONFLICT(project, key) DO UPDATE SET value = excluded.value",
        params![project, key, value],
    )
    .db()?;
    Ok(())
}

/// A cached gate result for a tree.
#[derive(Debug, Clone)]
pub struct GateRow {
    pub result: String,
    pub passed: Vec<String>,
    pub failed: Vec<String>,
    pub code: Option<i32>,
    pub log: String,
    pub charged: bool,
}

pub fn list(v: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(v).unwrap_or_default()
}

pub fn gate_get(c: &Connection, project: &str, tree: &str) -> Result<Option<GateRow>> {
    let row = c
        .query_row(
            "SELECT result, passed_keys, failed_tests, code, log, charged FROM gates
         WHERE project = ?1 AND tree = ?2",
            params![project, tree],
            |r| {
                Ok(GateRow {
                    result: r.get(0)?,
                    passed: Vec::new(),
                    failed: list(&r.get::<_, String>(2)?),
                    code: r.get(3)?,
                    log: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    charged: r.get::<_, i64>(5)? != 0,
                })
                .map(|g| (g, r.get::<_, String>(1)))
            },
        )
        .optional()
        .db()?;
    match row {
        Some((mut g, stored)) => {
            g.passed = crate::passed::decode(c, project, &stored.db()?)?;
            Ok(Some(g))
        }
        None => Ok(None),
    }
}

pub fn json_list(v: &[String]) -> String {
    Value::from(v.to_vec()).to_string()
}

#[cfg(test)]
mod remember_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn remembers_within_a_read_only() {
        let runs = Cell::new(0);
        let f = || {
            runs.set(runs.get() + 1);
            Ok(runs.get())
        };
        assert_eq!(remember("k", f).unwrap(), 1);
        assert_eq!(remember("k", f).unwrap(), 2, "outside a read: every time");
        shared(|| {
            assert_eq!(remember("k", f).unwrap(), 3);
            assert_eq!(remember("k", f).unwrap(), 3, "kept for the read");
            assert_eq!(remember("other", f).unwrap(), 4);
            shared(|| assert_eq!(remember("k", f).unwrap(), 3, "a nested read shares it"));
        });
        assert_eq!(remember("k", f).unwrap(), 5, "forgotten when the read ends");
    }
}

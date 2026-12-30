//! What each gate run proved. Every run is kept in `gate_runs` with its
//! scope; `gates` holds the newest full result per tree and nothing else,
//! so whoever reads `gates` can only meet full proof. An affected result
//! answers an affected request for the same tree on the same base.

use super::Tree;
use crate::config::{Config, Repo};
use crate::db::{self, Db, GateRow};
use crate::error::Result;
use crate::events::now_i64;
use crate::gate::Ran;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

/// How much of the project's tests a gate runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Full,
    /// The tests the change can reach, and those its criteria cite.
    Affected,
}

impl Scope {
    pub fn word(self) -> &'static str {
        match self {
            Scope::Full => "full",
            Scope::Affected => "affected",
        }
    }
}

/// What the run that was asked for `asked` really ran, by the gate's own
/// report. A gate that ran more says `full`; one that says nothing is taken
/// at the least it was asked for.
pub fn ran_scope(asked: Scope, results: &std::path::Path, run: &str, tree: &str) -> Scope {
    let says = std::fs::read_to_string(results.join(super::rerun::REPORT))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(t.trim_start_matches('\u{feff}')).ok())
        .filter(|v| v["run"] == run && v["tree"] == tree);
    match says.as_ref().and_then(|v| v["scope"].as_str()) {
        Some("full") => Scope::Full,
        Some(_) => Scope::Affected,
        None => asked,
    }
}

/// kv `{referee, at}`: this gate ran some tests when all were asked for.
const PARTIAL: &str = "gate_ran_partial";
const PARTIAL_MS: i64 = 15 * 60_000;
const PARTIAL_WHY: &str = "the gate ran only some tests though GATE_SCOPE was full, so nothing \
     is proven: the gate script must run every test unless GATE_SCOPE is affected (aiq tries \
     again every 15 min, or as soon as the gate command changes)";

/// Notes that the gate cannot give full proof; returns why its tree waits.
pub fn partial(repo: &Repo, fair: &str) -> Result<String> {
    let c = db::open()?;
    let v = json!({"referee": fair, "at": now_i64()});
    db::kv_set(&c, &repo.project, PARTIAL, &v.to_string())?;
    Ok(PARTIAL_WHY.to_string())
}

/// The same answer without another gate, for a while.
pub fn partial_lately(repo: &Repo, fair: &str) -> Result<Option<String>> {
    let c = db::open()?;
    let v: Value = db::kv_get(&c, &repo.project, PARTIAL)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null);
    let recent = v["at"]
        .as_i64()
        .is_some_and(|at| now_i64() - at < PARTIAL_MS);
    Ok((v["referee"] == fair && recent).then(|| PARTIAL_WHY.to_string()))
}

/// Keeps a finished run, inside the caller's transaction.
pub fn put(
    c: &Connection,
    repo: &Repo,
    t: &Tree,
    ran: &Ran,
    scope: Scope,
    fair: &str,
    holdout: bool,
) -> Result<()> {
    let result = if ran.code == Some(0) { "green" } else { "red" };
    let failed = db::json_list(&ran.failed);
    let members = db::json_list(t.members);
    let seconds = i64::try_from(ran.seconds).unwrap_or(0);
    let log = ran.log.to_string_lossy().to_string();
    let now = now_i64();
    let passed = crate::passed::encode(c, &repo.project, &ran.passed)?;
    // A full run's passed list is kept once, in `gates`.
    let kept = if scope == Scope::Full { "[]" } else { &passed };
    c.execute(
        "INSERT INTO gate_runs(project, tree, base_main, members, scope, result, passed_keys,
                               failed_tests, code, seconds, finished, log, referee, holdout)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            repo.project,
            t.tree,
            t.main,
            members,
            scope.word(),
            result,
            kept,
            failed,
            ran.code,
            seconds,
            now,
            log,
            fair,
            holdout,
        ],
    )
    .db()?;
    if scope == Scope::Full {
        c.execute(
            "INSERT INTO gates(project, tree, base_main, members, result, passed_keys, failed_tests,
                               code, seconds, finished, log, charged)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0)
             ON CONFLICT(project, tree) DO UPDATE SET base_main = excluded.base_main,
               members = excluded.members, result = excluded.result,
               passed_keys = excluded.passed_keys, failed_tests = excluded.failed_tests,
               code = excluded.code, seconds = excluded.seconds, finished = excluded.finished,
               log = excluded.log, charged = 0",
            params![
                repo.project,
                t.tree,
                t.main,
                members,
                result,
                passed,
                failed,
                ran.code,
                seconds,
                now,
                log
            ],
        )
        .db()?;
        db::kv_set(c, &repo.project, &referee_key(t.tree), fair)?;
    }
    Ok(())
}

fn referee_key(tree: &str) -> String {
    format!("gate_referee:{tree}")
}

/// The full result of `tree`, if it was earned under a referee `same`
/// accepts; one with none on record is not known to be.
fn full(
    c: &Connection,
    repo: &Repo,
    tree: &str,
    same: impl Fn(&str) -> bool,
) -> Result<Option<GateRow>> {
    let same = db::kv_get(c, &repo.project, &referee_key(tree))?.is_some_and(|r| same(&r));
    Ok(db::gate_get(c, &repo.project, tree)?.filter(|_| same))
}

/// The referee the newest green run of `tree` was earned under, of any
/// scope; `None` when no such run is on record.
pub fn earned_under(repo: &Repo, tree: &str) -> Result<Option<String>> {
    let c = db::open()?;
    c.query_row(
        "SELECT referee FROM gate_runs WHERE project = ?1 AND tree = ?2
         AND result = 'green' AND void = 0 ORDER BY id DESC LIMIT 1",
        params![repo.project, tree],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()
    .db()
    .map(|r| r.flatten().filter(|r| !r.is_empty()))
}

/// The kept result that answers a request for `t`: a full one always, an
/// affected one only when that is what is asked for.
pub fn cached(c: &Connection, repo: &Repo, t: &Tree, fair: &str) -> Result<Option<GateRow>> {
    let whole = full(c, repo, t.tree, |r| r == fair)?;
    if whole.is_some() || t.scope == Scope::Full {
        return Ok(whole);
    }
    let row = c
        .query_row(
            "SELECT result, passed_keys, failed_tests, code, log, charged FROM gate_runs
             WHERE project = ?1 AND tree = ?2 AND base_main = ?3 AND referee = ?4
               AND scope = 'affected' AND void = 0 ORDER BY id DESC LIMIT 1",
            params![repo.project, t.tree, t.main, fair],
            |r| {
                Ok((
                    GateRow {
                        result: r.get(0)?,
                        passed: Vec::new(),
                        failed: db::list(&r.get::<_, String>(2)?),
                        code: r.get(3)?,
                        log: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                        charged: r.get::<_, i64>(5)? != 0,
                    },
                    r.get::<_, String>(1)?,
                ))
            },
        )
        .optional()
        .db()?;
    Ok(match row {
        Some((mut g, keys)) => {
            g.passed = crate::passed::decode(c, &repo.project, &keys)?;
            Some(g)
        }
        None => None,
    })
}

/// Whether `tree` has a full green result under the referee in force.
pub fn proven(repo: &Repo, cfg: &Config, tree: &str) -> Result<bool> {
    let c = db::open()?;
    let now = crate::referee::now(repo, cfg)?;
    let kept = full(&c, repo, tree, |r| crate::referee::stands(r, &now))?;
    Ok(kept.is_some_and(|g| g.result == "green"))
}

/// Whether any gate, of any scope, passed `tree`.
pub fn any_green(repo: &Repo, tree: &str) -> Result<bool> {
    let c = db::open()?;
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM gate_runs
         WHERE project = ?1 AND tree = ?2 AND result = 'green' AND void = 0)",
        params![repo.project, tree],
        |r| r.get(0),
    )
    .db()
}

/// The failed tests of the newest run of `tree`, whatever its scope.
pub fn failed_of(repo: &Repo, tree: &str) -> Result<Vec<String>> {
    let c = db::open()?;
    let row: Option<String> = c
        .query_row(
            "SELECT failed_tests FROM gate_runs WHERE project = ?1 AND tree = ?2 AND void = 0
             ORDER BY id DESC LIMIT 1",
            params![repo.project, tree],
            |r| r.get(0),
        )
        .optional()
        .db()?;
    Ok(row.map(|l| db::list(&l)).unwrap_or_default())
}

/// Forgets the results of `tree`, so its next gate runs afresh: they said
/// nothing about the change. The runs stay on record as void.
pub fn forget(c: &Connection, project: &str, tree: &str) -> Result<()> {
    for sql in [
        "DELETE FROM gates WHERE project = ?1 AND tree = ?2",
        "UPDATE gate_runs SET void = 1 WHERE project = ?1 AND tree = ?2",
    ] {
        c.execute(sql, params![project, tree]).db()?;
    }
    Ok(())
}

/// Records that the red gate of `tree` was written to ait as a refusal.
pub fn charged(repo: &Repo, tree: &str) -> Result<()> {
    let c = db::open()?;
    db::write(&c, |c| {
        for sql in [
            "UPDATE gates SET charged = 1 WHERE project = ?1 AND tree = ?2",
            "UPDATE gate_runs SET charged = 1
             WHERE id = (SELECT MAX(id) FROM gate_runs WHERE project = ?1 AND tree = ?2)",
        ] {
            c.execute(sql, params![repo.project, tree]).db()?;
        }
        Ok(())
    })
}

/// The tests the newest green gate of `id` passed, of any scope: a gate
/// always runs the tests its members cite.
pub fn passed_for(repo: &Repo, id: &str) -> Result<Vec<String>> {
    let c = db::open()?;
    let keys: Option<String> = c
        .query_row(
            "SELECT CASE r.scope WHEN 'full' THEN g.passed_keys ELSE r.passed_keys END
             FROM gate_runs r LEFT JOIN gates g ON g.project = r.project AND g.tree = r.tree
             WHERE r.project = ?1 AND r.result = 'green' AND r.void = 0
               AND EXISTS (SELECT 1 FROM json_each(r.members) WHERE value = ?2)
             ORDER BY r.id DESC LIMIT 1",
            params![repo.project, id],
            |r| r.get(0),
        )
        .optional()
        .db()?
        .flatten();
    match keys {
        Some(k) => crate::passed::decode(&c, &repo.project, &k),
        None => Ok(Vec::new()),
    }
}

//! A broken gate environment holds every gate. Main's own tree, which
//! passed a gate before, failed afresh the way two different issues just
//! did ([`crate::mainred::after_red`]): nothing in the code changed, so
//! the machine did. No issue is charged meanwhile; one Needs-you item
//! (`gate_alarm`) says so, and each integration pass proves main again,
//! never from the cache, at most every 15 minutes, doubling to 60. The
//! first green lifts the hold.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use serde_json::{Value, json};

/// The hold (kv): `{what, tests, since, main, n, next}`.
pub const KEY: &str = "env_broken";

const WAIT_MS: i64 = 15 * 60_000;

fn read(c: &rusqlite::Connection, project: &str) -> Result<Option<Value>> {
    Ok(db::kv_get(c, project, KEY)?
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .filter(Value::is_object))
}

fn why(h: &Value) -> String {
    format!(
        "the gate's environment is broken: main's own tree, which passed before, fails the \
         same way ({}); nobody is charged, and every gate waits until main passes again \
         (next try after {})",
        h["what"].as_str().unwrap_or(""),
        crate::holds::clock(h["next"].as_i64().unwrap_or(0))
    )
}

/// Holds every gate: main (`main`) failed the way `id` and another issue
/// did (`what`; `tests`, the failed tests both shared, cited when main is
/// proven again). `id`'s red of `tree` is dropped from the cache, so its
/// next gate runs afresh. Returns the reason `id` waits.
pub fn start(
    repo: &Repo,
    id: &str,
    tree: &str,
    main: &str,
    what: &str,
    tests: &[String],
) -> Result<String> {
    let now = now_i64();
    let h = json!({"what": what, "tests": tests, "since": now, "main": main, "n": 1,
        "next": now + WAIT_MS});
    let c = db::open()?;
    db::write(&c, |c| {
        db::kv_set(c, &repo.project, KEY, &h.to_string())?;
        c.execute(
            "DELETE FROM gates WHERE project = ?1 AND tree = ?2",
            rusqlite::params![repo.project, tree],
        )
        .db()?;
        Ok(())
    })?;
    let text = format!(
        "the gate's environment is broken: main's own tree, which passed before, now fails \
         the same way different issues did ({what}). Nobody is charged and every gate waits. \
         NEXT: fix the machine (a service the tests need, disk, memory); aiq proves main \
         again by itself and resumes"
    );
    crate::canary::raise(
        &c,
        &repo.project,
        crate::redgate::ALARM,
        &text,
        &Value::Null,
    )?;
    events::append(
        repo,
        Some(id),
        "integrate",
        "env-broken",
        json!({"what": what, "main": main}),
    )?;
    Ok(why(&h))
}

/// While the hold lasts: why every gate waits. When its time is due, main
/// is gated afresh first; green lifts the hold (`None`).
pub fn check(repo: &Repo, cfg: &Config, main: &str) -> Result<Option<String>> {
    let c = db::open()?;
    let Some(mut h) = read(&c, &repo.project)? else {
        return Ok(None);
    };
    if now_i64() < h["next"].as_i64().unwrap_or(0) {
        return Ok(Some(why(&h)));
    }
    let tests: Vec<String> = serde_json::from_value(h["tests"].clone()).unwrap_or_default();
    match crate::mainred::gate_main(repo, cfg, main, true, &tests)? {
        Ok(None) => {
            let c = db::open()?;
            db::kv_set(&c, &repo.project, KEY, "")?;
            crate::canary::raise(&c, &repo.project, crate::redgate::ALARM, "", &Value::Null)?;
            events::append(
                repo,
                None,
                "integrate",
                "env-ok",
                json!({"main": main, "since": h["since"]}),
            )?;
            Ok(None)
        }
        Ok(Some(_)) => {
            let n = h["n"].as_i64().unwrap_or(1) + 1;
            h["n"] = json!(n);
            h["next"] = json!(now_i64() + (WAIT_MS << (n - 1).min(2)));
            let c = db::open()?;
            db::kv_set(&c, &repo.project, KEY, &h.to_string())?;
            Ok(Some(why(&h)))
        }
        // No room for a gate now: still held, tried on the next pass.
        Err(_) => Ok(Some(why(&h))),
    }
}

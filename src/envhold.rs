//! A cause outside every change holds every gate, charging nobody, with one
//! Needs-you item (`gate_alarm`). `machine`: main's own tree, which passed
//! before, failed afresh as two issues did ([`crate::mainred::after_red`]);
//! lifted by main's next green. `tracker`: the gate's tracker check failed
//! on issues outside it ([`crate::redgate::others`]); lifted once aiq's own
//! `ait check --git` stops naming them, or by time when it never did.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db;
use crate::error::Result;
use crate::events::{self, now_i64};
use serde_json::{Value, json};

/// The hold (kv): `{cause, what, said, unproven, tests, ids, mode, since,
/// main, n, next, bug, filed}`.
pub const KEY: &str = "env_broken";

/// The last tracker hold aiq's own check lifted (kv): `{ids, at, n}`.
const LIFTED: &str = "tracker_lifted";

const WAIT_MS: i64 = 15 * 60_000;
/// How often a tracker hold asks ait again.
const CHECK_MS: i64 = 5 * 60_000;
/// A tracker red this soon after a lift by aiq's check: aiq's check does
/// not see what the gate's does.
const CAME_BACK_MS: i64 = 60 * 60_000;

fn read(c: &rusqlite::Connection, project: &str) -> Result<Option<Value>> {
    Ok(db::kv_get(c, project, KEY)?
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .filter(Value::is_object))
}

fn why(h: &Value) -> String {
    let next = crate::holds::clock(h["next"].as_i64().unwrap_or(0));
    if h["cause"] == "tracker" {
        let how = if h["mode"] == "check" {
            "aiq asks ait again every 5 minutes"
        } else {
            "aiq's own `ait check --git` does not see it, so the gate is tried again"
        };
        return format!(
            "{}: every gate waits until the tracker is fixed, and nobody is charged \
             ({how}; next after {next})",
            h["what"].as_str().unwrap_or("")
        );
    }
    format!(
        "the gate's environment is broken: {} ({}); nobody is charged, and every gate waits until main passes again \
         (next try after {next})",
        h["said"].as_str().unwrap_or(SAME_WAY),
        h["what"].as_str().unwrap_or("")
    )
}

const SAME_WAY: &str = "main's own tree, which passed before, now fails the same way different \
                        issues did";

/// What main's own gate showed.
pub enum How {
    /// It passed before and now fails as the issues did.
    SameWay,
    /// The machine failed during it; `proven`: that tree passed before.
    Machine { proven: bool },
}

/// Holds every gate: main (`main`) failed as `how` says (`what`; `tests`,
/// cited when main is proven again). `id`'s red of `tree` is dropped from the cache, so its
/// next gate runs afresh. Returns the reason `id` waits.
pub fn start(
    repo: &Repo,
    id: &str,
    tree: &str,
    main: &str,
    what: &str,
    tests: &[String],
    how: How,
) -> Result<String> {
    let now = now_i64();
    let said = match how {
        How::SameWay => SAME_WAY,
        How::Machine { .. } => "the machine failed during main's own gate",
    };
    let unproven = matches!(how, How::Machine { proven: false });
    let h = json!({"cause": "machine", "what": what, "said": said, "unproven": unproven, "tests": tests, "since": now,
        "main": main, "n": 1, "next": now + WAIT_MS});
    hold(repo, tree, &h)?;
    let text = format!(
        "the gate's environment is broken: {said} ({what}). Nobody is charged and every gate waits. \
         NEXT: fix the machine (a service the tests need, disk, memory); aiq proves main \
         again by itself and resumes"
    );
    let c = db::open()?;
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

/// Stores the hold and drops the red of `tree` from the cache together.
fn hold(repo: &Repo, tree: &str, h: &Value) -> Result<()> {
    let c = db::open()?;
    db::write(&c, |c| {
        db::kv_set(c, &repo.project, KEY, &h.to_string())?;
        crate::jobs::forget(c, &repo.project, tree)
    })
}

/// Holds every gate: the gate of `members` (tree `tree`) failed its
/// tracker check on `ids` only (`what` says so). aiq asks ait itself: when
/// its own check names `ids`, the hold lasts until it stops naming them;
/// when it does not (or a hold it lifted came straight back), the gate is
/// tried again after 15 minutes, doubling to 60. Returns the reason the
/// members wait.
pub fn tracker(
    ait: &Ait,
    repo: &Repo,
    members: &[String],
    tree: &str,
    ids: &[String],
    what: &str,
) -> Result<String> {
    let now = now_i64();
    let c = db::open()?;
    let lifted: Value = db::kv_get(&c, &repo.project, LIFTED)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null);
    let back = lifted["at"]
        .as_i64()
        .is_some_and(|at| now - at < CAME_BACK_MS)
        && lifted["ids"]
            .as_array()
            .is_some_and(|a| a.iter().any(|i| ids.iter().any(|x| i == x)));
    let seen = !back
        && ait
            .check_git()
            .is_ok_and(|named| ids.iter().any(|i| named.contains(i)));
    let n = if back {
        lifted["n"].as_i64().unwrap_or(1) + 1
    } else {
        1
    };
    let (mode, wait) = if seen {
        ("check", CHECK_MS)
    } else {
        ("time", WAIT_MS << (n - 1).clamp(0, 2))
    };
    let h = json!({"cause": "tracker", "what": what, "ids": ids, "mode": mode, "since": now,
        "n": n, "next": now + wait});
    hold(repo, tree, &h)?;
    let list = ids.join(", ");
    let text = if seen {
        format!(
            "{what}: aiq's own `ait check --git` names {list} too, so no gate can pass. \
             Nobody is charged and every gate waits. NEXT: fix what `ait check --git` says \
             about {list} (for a finished issue whose work is not on main: land it, or set \
             it back or to dropped); aiq checks every 5 minutes and resumes by itself"
        )
    } else {
        format!(
            "{what}: no gate can pass while the gate's tracker check names {list}, and aiq's \
             own `ait check --git` does not see it, so it tries the gate again every 15 to 60 \
             minutes. Nobody is charged. NEXT: run the gate's tracker check by hand and fix \
             what it names in ait"
        )
    };
    crate::canary::raise(
        &c,
        &repo.project,
        crate::redgate::ALARM,
        &text,
        &Value::Null,
    )?;
    events::append(
        repo,
        (members.len() == 1).then(|| members[0].as_str()),
        "integrate",
        "tracker-broken",
        json!({"ids": ids, "mode": mode, "members": members}),
    )?;
    Ok(why(&h))
}

/// While the hold lasts: why every gate waits. When its time is due, the
/// cause is checked again: main gated afresh (machine), or aiq's own
/// tracker check (tracker); gone lifts the hold (`None`). Main is also tried
/// at once when its tree is another one. Comes with the bug whose fix may
/// pass the hold (empty: none): once a try shows no machine cause and the
/// same tests fail, main's code may be what is broken, and then only a fix
/// ends it. The hold stays, since a repaired machine ends it too.
pub fn check(ait: &Ait, repo: &Repo, cfg: &Config, main: &str) -> Result<Option<(String, String)>> {
    let c = db::open()?;
    let Some(mut h) = read(&c, &repo.project)? else {
        return Ok(None);
    };
    let machine = h["cause"] == "machine";
    let moved = machine && moved(repo, h["main"].as_str().unwrap_or(""), main)?;
    if now_i64() < h["next"].as_i64().unwrap_or(0) && !moved {
        return Ok(Some(told(&h)));
    }
    if !machine {
        return Ok(tracker_due(ait, repo, h)?.map(|why| (why, String::new())));
    }
    let tests: Vec<String> = serde_json::from_value(h["tests"].clone()).unwrap_or_default();
    let data = json!({"main": main, "since": h["since"]});
    let red = match crate::mainred::gate_main(repo, cfg, main, true, &tests)? {
        Ok(None) => {
            lift(repo, "env-ok", data, true)?;
            crate::mainred::moot(ait, h["filed"].as_str().unwrap_or(""))?;
            return Ok(None);
        }
        // No room for a gate now: still held, tried on the next pass.
        Err(_) => return Ok(Some(told(&h))),
        Ok(Some(red)) => red,
    };
    let clean = red.machine().is_none();
    if clean && h["unproven"] == true {
        // A main never seen green that the machine let finish: its red is
        // its own, and the next red there settles it (crate::mainred).
        lift(repo, "env-ok", data, true)?;
        return Ok(None);
    }
    let n = if moved {
        1
    } else {
        h["n"].as_i64().unwrap_or(1) + 1
    };
    h["n"] = json!(n);
    h["main"] = json!(main);
    h["next"] = json!(now_i64() + (WAIT_MS << (n - 1).clamp(0, 2)));
    let same = tests.iter().any(|t| red.tests.contains(t));
    let few = red.tests.len() <= crate::jobs::rerun::MOST;
    // Told anew by each try: a machine that fails again, other tests or a
    // closed bug end the exception.
    h["bug"] = json!("");
    if clean && same && few {
        h["bug"] = json!(crate::mainred::bug(ait, cfg, main, &red.tests)?);
        h["filed"] = h["bug"].clone();
    }
    let c = db::open()?;
    db::kv_set(&c, &repo.project, KEY, &h.to_string())?;
    Ok(Some(told(&h)))
}

/// Why every gate waits, and the bug whose fix need not.
fn told(h: &Value) -> (String, String) {
    let bug = h["bug"].as_str().unwrap_or("").to_string();
    let why = why(h);
    if bug.is_empty() {
        return (why, bug);
    }
    (format!("{why}; only {bug} may be gated"), bug)
}

/// Whether main's tree is another one than when the hold was last tried.
fn moved(repo: &Repo, then: &str, main: &str) -> Result<bool> {
    if then == main || crate::git::commit(&repo.root, then)?.is_none() {
        return Ok(false);
    }
    Ok(crate::mainred::tree_of(repo, then)? != crate::mainred::tree_of(repo, main)?)
}

/// Whether a machine hold is on, and the bug whose fix may pass it.
pub fn machine(repo: &Repo) -> Result<Option<String>> {
    let c = db::open()?;
    Ok(read(&c, &repo.project)?
        .filter(|h| h["cause"] == "machine")
        .map(|h| h["bug"].as_str().unwrap_or("").to_string()))
}

/// A tracker hold whose time is due: by time, the gate is tried again; by
/// check, lifted once aiq's own check names none of its issues.
fn tracker_due(ait: &Ait, repo: &Repo, mut h: Value) -> Result<Option<String>> {
    let ids: Vec<String> = serde_json::from_value(h["ids"].clone()).unwrap_or_default();
    if h["mode"] == "check" {
        // A check that cannot run keeps the hold, tried again later.
        let named = ait.check_git().ok();
        if named
            .as_ref()
            .is_none_or(|n| ids.iter().any(|i| n.contains(i)))
        {
            h["next"] = json!(now_i64() + CHECK_MS);
            let c = db::open()?;
            db::kv_set(&c, &repo.project, KEY, &h.to_string())?;
            return Ok(Some(why(&h)));
        }
    }
    let c = db::open()?;
    let n = if h["mode"] == "check" {
        1
    } else {
        h["n"].as_i64().unwrap_or(1)
    };
    db::kv_set(
        &c,
        &repo.project,
        LIFTED,
        &json!({"ids": ids, "at": now_i64(), "n": n}).to_string(),
    )?;
    // By time, the item stays until a gate passes (redgate::env_clear):
    // the retry may come straight back.
    lift(
        repo,
        "tracker-ok",
        json!({"ids": ids, "mode": h["mode"], "since": h["since"]}),
        h["mode"] == "check",
    )?;
    Ok(None)
}

fn lift(repo: &Repo, to: &str, data: Value, clear: bool) -> Result<()> {
    let c = db::open()?;
    db::kv_set(&c, &repo.project, KEY, "")?;
    if clear {
        crate::canary::raise(&c, &repo.project, crate::redgate::ALARM, "", &Value::Null)?;
    }
    events::append(repo, None, "integrate", to, data)
}

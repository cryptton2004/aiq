//! Auto-revert: when the full run on main is red and one landed issue is
//! clearly the cause, its merge is taken back off main and the issue goes
//! back to its builder. One stored operation (kv [`OP`]) with phases, each
//! safe to repeat, so a crash resumes it. While it lasts nothing else is
//! gated or published. Whatever is unclear keeps the ordinary red-main path.

mod branch;
mod search;

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use crate::publish::{self, Verdict};
use crate::reconcile::{self, short};
use crate::redgate::Class;
use crate::{git, integrate, jobs, mainred, queue};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::Duration;

const OP: &str = "auto_revert";
/// kv `reverted:<ID>`: the merge taken back, kept for that issue's gates.
const DONE: &str = "reverted:";
/// The revert commit's trailer naming the merge it takes back.
const TRAILER: &str = "Reverts-Merge: ";
const MACHINE_MS: i64 = 15 * 60_000;
/// Gates of a revert that say nothing about it before it is given up, and
/// tries of the tracker step.
const TRIES: i64 = 3;

fn read(repo: &Repo) -> Result<Option<Value>> {
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, OP)?.and_then(|v| serde_json::from_str(&v).ok()))
}

fn write(repo: &Repo, op: &Value) -> Result<()> {
    let c = db::open()?;
    db::kv_set(&c, &repo.project, OP, &op.to_string())
}

fn end(repo: &Repo) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "DELETE FROM kv WHERE project = ?1 AND key = ?2",
        rusqlite::params![repo.project, OP],
    )
    .db()?;
    Ok(())
}

fn s<'a>(op: &'a Value, k: &str) -> &'a str {
    op[k].as_str().unwrap_or("")
}

/// Why nothing else may be gated or published: a revert is under way.
pub fn active(repo: &Repo) -> Result<Option<String>> {
    Ok(read(repo)?.map(|op| why(&op)))
}

fn why(op: &Value) -> String {
    let more = op["wait"]
        .as_str()
        .filter(|w| !w.is_empty())
        .map(|w| format!(" ({w})"))
        .unwrap_or_default();
    format!(
        "{} broke main and is being taken back off it{more}; everything else waits for that",
        s(op, "issue")
    )
}

/// After a red full run of `main`: begins taking back the one landed issue
/// that broke `tests`. False when the cause is not clear enough.
pub fn start(
    repo: &Repo,
    cfg: &Config,
    main: &str,
    pending: &[String],
    tests: &[String],
) -> Result<bool> {
    if !cfg.on("auto_revert") || !queue::list(repo)?.is_empty() {
        return Ok(false);
    }
    let found = match search::culprit(repo, cfg, main, pending, tests)? {
        Ok(f) => f,
        Err(why) => {
            let data = json!({"main": main, "tests": tests, "reason": why});
            events::append(repo, None, "main", "no-revert", data)?;
            return Ok(false);
        }
    };
    let subject = format!("Revert {}: it broke main", found.issue);
    let body = format!(
        "The full run on main failed {} since this merge.",
        crate::output::line(&tests.join(", "), 400)
    );
    let trailer = format!("{TRAILER}{}", found.merge);
    let revert = git::ok(
        &repo.root,
        &[
            "commit-tree",
            &found.tree,
            "-p",
            main,
            "-m",
            &subject,
            "-m",
            &body,
            "-m",
            &trailer,
        ],
    )?;
    write(
        repo,
        &json!({"phase": "gate", "main": main, "issue": found.issue, "merge": found.merge,
            "tests": tests, "tree": found.tree, "revert": revert}),
    )?;
    let data = json!({"main": main, "merge": found.merge, "tests": tests, "revert": revert});
    events::append(repo, Some(&found.issue), "main", "revert-started", data)?;
    Ok(true)
}

/// Carries the stored revert on, under the gate lock. `Some(why)`: every
/// gate waits for it. `None`: there is none, or it ended just now.
pub fn resume(ait: &Ait, repo: &Repo, cfg: &Config) -> Result<Option<String>> {
    let Some(mut op) = read(repo)? else {
        return Ok(None);
    };
    if op["next"].as_i64().is_some_and(|n| now_i64() < n) {
        return Ok(Some(why(&op)));
    }
    op["wait"] = Value::Null;
    if s(&op, "phase") == "gate" && !gate(ait, repo, cfg, &mut op)? {
        return Ok(read(repo)?.map(|op| why(&op)));
    }
    if s(&op, "phase") == "publish" && !take_back(ait, repo, cfg, &mut op)? {
        return Ok(read(repo)?.map(|op| why(&op)));
    }
    if s(&op, "phase") == "send-back" {
        send_back(ait, repo, cfg, &mut op)?;
    }
    Ok(read(repo)?.map(|op| why(&op)))
}

/// Gives the revert up: main stays red and its fix is built instead.
fn give_up(ait: &Ait, repo: &Repo, cfg: &Config, op: &Value, why: &str) -> Result<()> {
    let main = publish::main_sha(repo, cfg)?;
    let data = json!({"reason": why, "merge": op["merge"], "revert": op["revert"]});
    events::append(repo, Some(s(op, "issue")), "main", "revert-dropped", data)?;
    // A main that moved is asked anew by the next full run.
    if main == s(op, "main") && mainred::current(repo)?.is_none() {
        let tests: Vec<String> = serde_json::from_value(op["tests"].clone()).unwrap_or_default();
        mainred::file(ait, repo, cfg, None, &main, &tests)?;
    }
    end(repo)
}

fn wait(repo: &Repo, op: &mut Value, why: &str, ms: i64) -> Result<bool> {
    op["wait"] = json!(why);
    op["next"] = json!(now_i64() + ms);
    write(repo, op)?;
    Ok(false)
}

/// The full gate, holdout included, of main without the culprit. True once
/// it has passed.
fn gate(ait: &Ait, repo: &Repo, cfg: &Config, op: &mut Value) -> Result<bool> {
    let main = s(op, "main").to_string();
    if publish::main_sha(repo, cfg)? != main {
        give_up(ait, repo, cfg, op, "main moved before the revert was gated")?;
        return Ok(false);
    }
    let (tree, revert) = (s(op, "tree").to_string(), s(op, "revert").to_string());
    let cited: Vec<String> = serde_json::from_value(op["tests"].clone()).unwrap_or_default();
    let t = jobs::Tree {
        id: "revert",
        members: &[],
        main: &main,
        tip: &revert,
        tree: &tree,
        merge: &revert,
        cited: &cited,
        scope: jobs::Scope::Full,
        fresh: false,
    };
    let (msg, class) = match jobs::gate_tree(repo, cfg, &t)? {
        jobs::Outcome::Green { .. } => {
            op["phase"] = json!("publish");
            write(repo, op)?;
            jobs::fault("revert_gated");
            return Ok(true);
        }
        jobs::Outcome::Waiting(why) => return wait(repo, op, &why, 0),
        jobs::Outcome::EvidenceFailed(why) => (why, None),
        jobs::Outcome::Red { msg, class, .. } => (msg, Some(class)),
    };
    let n = op["n"].as_i64().unwrap_or(0) + 1;
    op["n"] = json!(n);
    let pause = match class {
        Some(Class::Environment(_) | Class::Hung | Class::TimedOut(_) | Class::Others(_)) => {
            Some(MACHINE_MS)
        }
        Some(Class::Flake(..) | Class::Suspect(..)) => Some(0),
        _ => None,
    };
    if let Some(ms) = pause.filter(|_| n < TRIES) {
        let c = db::open()?;
        db::write(&c, |c| jobs::forget(c, &repo.project, &tree))?;
        return wait(repo, op, &format!("its gate is run again: {msg}"), ms);
    }
    give_up(
        ait,
        repo,
        cfg,
        op,
        &format!("main without it is red too: {msg}"),
    )?;
    Ok(false)
}

/// Moves main onto the gated revert, exactly from the main it was gated on.
fn take_back(ait: &Ait, repo: &Repo, cfg: &Config, op: &mut Value) -> Result<bool> {
    let _held = crate::landed::lock_wait(repo, Duration::from_secs(10))?;
    let revert = s(op, "revert").to_string();
    let main = publish::main_sha(repo, cfg)?;
    // A crash after the move: it is on main already.
    if !git::is_ancestor(&repo.root, &revert, &main)? {
        if main != s(op, "main") || !queue::list(repo)?.is_empty() {
            let why = "main or the publish queue moved before the revert landed";
            give_up(ait, repo, cfg, op, why)?;
            return Ok(false);
        }
        match publish::publish(repo, cfg, &revert)? {
            Ok(_) | Err(Verdict::Done) => jobs::fault("revert_published"),
            Err(Verdict::Held { paths, reason }) => {
                let list = paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
                return wait(
                    repo,
                    op,
                    format!("{reason}: {list}").trim_end_matches(": "),
                    0,
                );
            }
            Err(_) => {
                give_up(ait, repo, cfg, op, "main moved before the revert landed")?;
                return Ok(false);
            }
        }
    }
    let c = db::open()?;
    db::write(&c, |c| {
        let id = s(op, "issue").to_string();
        db::kv_set(c, &repo.project, &format!("{DONE}{id}"), s(op, "merge"))?;
        op["phase"] = json!("send-back");
        op["n"] = json!(0);
        db::kv_set(c, &repo.project, OP, &op.to_string())?;
        let data = json!({"merge": op["merge"], "revert": revert, "tests": op["tests"]});
        events::append_on(c, repo, Some(&id), "main", "reverted", data)
    })?;
    crate::memo::forget();
    Ok(true)
}

/// Gives the issue back to its builder: its branch with the change on top
/// of the revert, and its state with the reason.
fn send_back(ait: &Ait, repo: &Repo, cfg: &Config, op: &mut Value) -> Result<()> {
    let id = s(op, "issue").to_string();
    let r = back(ait, repo, cfg, op, &id);
    let Err(e) = r else {
        return end(repo);
    };
    // Main is right again: only the tracker is behind.
    let n = op["n"].as_i64().unwrap_or(0) + 1;
    op["n"] = json!(n);
    if n < TRIES {
        wait(
            repo,
            op,
            &format!("sending it back failed: {}", e.message),
            0,
        )?;
        return Ok(());
    }
    let data =
        json!({"reason": e.message, "next": format!("ait reopen {id} --reason \"reverted\"")});
    events::append(repo, Some(&id), "main", "send-back-failed", data)?;
    end(repo)
}

fn back(ait: &Ait, repo: &Repo, cfg: &Config, op: &Value, id: &str) -> Result<()> {
    let revert = s(op, "revert");
    let kept = branch::restore(repo, cfg, id, op)?;
    jobs::fault("revert_branch");
    let mark = format!("reverted by {}", short(revert));
    let show = ait.show(id)?;
    let said = show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|n| n["body"].as_str().is_some_and(|b| b.contains(&mark)));
    if said {
        return Ok(());
    }
    if crate::ait::finished(&show["issue"]) {
        ait.call(&["reopen", id, "--reason", &mark, "--force"])?;
        jobs::fault("revert_reopened");
    }
    let tests: Vec<String> = serde_json::from_value(op["tests"].clone()).unwrap_or_default();
    let msg = format!(
        "it landed as {} and main's full run then failed {}; it was {mark}. {kept}",
        short(s(op, "merge")),
        tests.join(", ")
    );
    integrate::rework(ait, repo, cfg, id, "gate-red", &msg, true)?;
    Ok(())
}

/// The merges on main's own line that a later revert there took back.
pub fn undone(repo: &Repo, cfg: &Config) -> Result<BTreeSet<String>> {
    Ok(taken_back(repo, cfg)?.into_iter().map(|(m, _)| m).collect())
}

/// `(merge, revert)` for each, newest first.
fn taken_back(repo: &Repo, cfg: &Config) -> Result<Vec<(String, String)>> {
    let r = git::ok(
        &repo.root,
        &[
            "log",
            "--first-parent",
            "--no-merges",
            "-F",
            &format!("--grep={TRAILER}"),
            "--format=%H %(trailers:key=Reverts-Merge,valueonly,separator=%x20)",
            &repo.main_ref(cfg),
        ],
    )?;
    Ok(r.lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(r, m)| (m.trim().to_string(), r.to_string()))
        .filter(|(m, _)| m.len() >= 40)
        .collect())
}

/// Whether `id` was taken back off main before: its gates run every test.
pub fn was(repo: &Repo, id: &str) -> Result<bool> {
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, &format!("{DONE}{id}"))?.is_some())
}

/// Why `id` at `tip` waits: it was built on an issue that is off main now,
/// so merging it would land work without what it rests on.
pub fn holds(ait: &Ait, repo: &Repo, cfg: &Config, id: &str, tip: &str) -> Result<Option<String>> {
    for (merge, revert) in taken_back(repo, cfg)? {
        if !git::is_ancestor(&repo.root, &merge, tip)?
            || git::is_ancestor(&repo.root, &revert, tip)?
        {
            continue;
        }
        let msg = git::ok(&repo.root, &["log", "-1", "--format=%B", &merge])?;
        let Some(on) = crate::proof::issue_id(&msg).filter(|on| on != id) else {
            continue;
        };
        if reconcile::merged_on_main(repo, cfg, &on)?.is_none()
            && ait.show(&on)?["issue"]["state"] != "dropped"
        {
            return Ok(Some(format!(
                "it was built on {on}, which broke main and was taken back off it: it waits \
                 until {on} lands again"
            )));
        }
    }
    Ok(None)
}

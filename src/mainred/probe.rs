//! Asking main: a gate of its own tree, what its answer proves, and what
//! earlier answers said, so main is gated only when that can tell
//! something new.

use super::{kv, set, tree_of};
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::now_i64;
use crate::jobs;
use crate::redgate::Class;
use rusqlite::params;
use serde_json::{Value, json};

/// How long an answer of main settles later reds like the one it was
/// asked for.
const SETTLED_MS: i64 = 2 * 3_600_000;

/// Gates main's own tree (afresh when `fresh`, citing `cited`, the tests
/// in question); returns its red, `None` when green, or `Err(why)` when
/// the gate could not run (main's state is then not known: no bug is
/// filed). A green that left out a test of `cited` is asked about it.
pub fn gate_main(
    repo: &Repo,
    cfg: &Config,
    main: &str,
    fresh: bool,
    cited: &[String],
) -> Result<std::result::Result<Option<MainRed>, String>> {
    let tree = tree_of(repo, main)?;
    let t = jobs::Tree {
        id: "main",
        members: &[],
        main,
        tip: main,
        tree: &tree,
        merge: main,
        cited,
        scope: jobs::Scope::Full,
        fresh,
    };
    Ok(match jobs::gate_tree(repo, cfg, &t)? {
        jobs::Outcome::Green { passed, .. } => Ok(left_out(repo, cfg, main, cited, &passed)?),
        jobs::Outcome::Waiting(why) | jobs::Outcome::EvidenceFailed(why) => Err(why),
        jobs::Outcome::Red {
            diag,
            failed,
            class,
            ..
        } => Ok(Some(MainRed {
            tests: failed,
            sig: crate::batch::red_sig(&diag),
            class,
        })),
    })
}

/// Main's gate is green but lists passed tests without some of `cited`:
/// those are run alone on main (`recheck`), and the ones that fail make it
/// red. No answer leaves the gate's word: a fix may have renamed or removed
/// the test, and main would stay red for good.
fn left_out(
    repo: &Repo,
    cfg: &Config,
    main: &str,
    cited: &[String],
    passed: &[String],
) -> Result<Option<MainRed>> {
    let out: Vec<String> = cited
        .iter()
        .filter(|t| !t.starts_with("holdout"))
        .filter(|t| !super::known::speaks_for(passed, std::slice::from_ref(t)))
        .take(jobs::rerun::MOST)
        .cloned()
        .collect();
    if out.is_empty() || !cfg.values.contains_key("recheck") {
        return Ok(None);
    }
    let ran = crate::batch::culprit::rerun(repo, cfg, "main-tests", main, main, &out)?;
    let failed = ran.map(|r| r.failed).unwrap_or_default();
    let tests: Vec<String> = out
        .into_iter()
        .filter(|t| failed.iter().any(|f| crate::recheck::same_test(t, f)))
        .collect();
    Ok((!tests.is_empty()).then(|| MainRed {
        tests,
        sig: String::new(),
        class: Class::Branch,
    }))
}

/// Main's own red: its failed tests, its step and error text folded, and
/// whose fault it was.
pub struct MainRed {
    pub tests: Vec<String>,
    sig: String,
    pub class: Class,
}

impl MainRed {
    /// Whether it is the red a branch met.
    pub fn same(&self, failed: &[String], sig: &str) -> bool {
        alike(&self.tests, &self.sig, failed, sig)
    }

    /// What the machine did when it, not main's code, made the red.
    pub fn machine(&self) -> Option<String> {
        match &self.class {
            Class::Environment(why) | Class::Others(why) => Some(why.clone()),
            Class::Hung => Some("the gate hung".to_string()),
            Class::TimedOut(min) => Some(format!("the gate ran out of time after {min} min")),
            _ => None,
        }
    }

    /// What failed, for people: its tests, else its step and first error.
    pub fn names(&self) -> Vec<String> {
        if self.tests.is_empty() {
            vec![crate::output::line(&self.sig.replace('\n', ": "), 160)]
        } else {
            self.tests.clone()
        }
    }

    /// Only known flaky tests failed.
    pub fn flake(&self) -> bool {
        matches!(self.class, Class::Flake(..))
    }
}

/// Two reds are alike with a failed test in common, or, when neither names
/// a test, with the same step and error text.
fn alike(tests: &[String], text: &str, failed: &[String], sig: &str) -> bool {
    failed.iter().any(|t| tests.contains(t))
        || (failed.is_empty() && tests.is_empty() && !sig.is_empty() && text == sig)
}

/// Whether an answer of main (kv `v`, for `tree`) speaks for what a red
/// `failed`: the tests it was `asked` about and those its gate passed. One
/// main's gate left out is not settled by an answer about another.
fn covers(repo: &Repo, tree: &str, v: &Value, failed: &[String], paths: &[String]) -> Result<bool> {
    let c = db::open()?;
    let mut ran = db::gate_get(&c, &repo.project, tree)?.map_or(Vec::new(), |g| g.passed);
    if ran.is_empty() {
        return Ok(true);
    }
    ran.extend(serde_json::from_value::<Vec<String>>(v["asked"].clone()).unwrap_or_default());
    Ok(!super::known::skipped(repo, &ran, failed, paths)?)
}

/// `v` with `asked` added to what the answer kept in `old` was asked for,
/// when both are about the same `key`.
fn asking(mut v: Value, old: &Value, key: &str, asked: &[String]) -> Value {
    let mut all: Vec<String> = if old[key] == v[key] {
        serde_json::from_value(old["asked"].clone()).unwrap_or_default()
    } else {
        Vec::new()
    };
    all.extend(
        asked
            .iter()
            .filter(|t| !all.contains(t))
            .cloned()
            .collect::<Vec<_>>(),
    );
    v["asked"] = json!(all);
    v
}

/// Whether nothing says that main passes what a red `failed`: its tree was
/// never asked about it, and has no green gate though aiq has published (aiq
/// publishes only gated trees, so someone else moved main and may have
/// broken it), or a `green` one that skipped a test the change
/// (`paths`) does not touch.
pub fn unproven(
    repo: &Repo,
    tree: &str,
    green: Option<&[String]>,
    failed: &[String],
    paths: &[String],
) -> Result<bool> {
    let last = kv(repo, tried::KEY)?;
    if last["tree"] == tree {
        return Ok(!covers(repo, tree, &last, failed, paths)?);
    }
    if let Some(green) = green {
        return super::known::skipped(repo, green, failed, paths);
    }
    if jobs::any_green(repo, tree)? {
        return Ok(false);
    }
    let c = db::open()?;
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE project = ?1
         AND kind = 'publish' AND to_state = 'published')",
        params![repo.project],
        |r| r.get(0),
    )
    .db()
}

/// Whether the tests the red of `tree` failed, and failed again on its
/// rerun, all pass when run alone on `main` (`recheck`).
pub fn passes(
    repo: &Repo,
    cfg: &Config,
    tree: &str,
    main: &str,
    failed: &[String],
) -> Result<bool> {
    let fit = !failed.is_empty()
        && failed.len() <= jobs::rerun::MOST
        && !failed.iter().any(|t| t.starts_with("holdout"))
        && cfg.values.contains_key("recheck")
        && jobs::rerun::kept(repo, tree)? == jobs::rerun::Word::Failed;
    Ok(fit
        && crate::batch::culprit::probe(repo, cfg, "main-tests", main, main, failed)?
            == Some("green"))
}

/// Whether kv `v` is about `of` (its `key`) and younger than `ms`.
fn young(v: &Value, key: &str, of: &str, ms: i64) -> bool {
    v[key] == of && v["at"].as_i64().is_some_and(|at| now_i64() - at < ms)
}

/// Main's last fresh green gate: kv `{main, at, asked}`.
pub mod proven {
    use super::*;
    const KEY: &str = "main_proven_green";

    pub fn lately(
        repo: &Repo,
        main: &str,
        tree: &str,
        failed: &[String],
        paths: &[String],
    ) -> Result<bool> {
        let v = kv(repo, KEY)?;
        Ok(young(&v, "main", main, SETTLED_MS) && covers(repo, tree, &v, failed, paths)?)
    }

    pub fn mark(repo: &Repo, main: &str, asked: &[String]) -> Result<()> {
        let v = json!({"main": main, "at": now_i64()});
        set(repo, KEY, &asking(v, &kv(repo, KEY)?, "main", asked))
    }
}

/// The main tree last red in another way than the red it was asked for,
/// and how: kv `{tree, at, tests, sig, asked}`.
pub mod tried {
    use super::*;
    pub const KEY: &str = "main_tried";

    pub fn lately(repo: &Repo, tree: &str, failed: &[String], paths: &[String]) -> Result<bool> {
        let v = kv(repo, KEY)?;
        Ok(young(&v, "tree", tree, SETTLED_MS) && covers(repo, tree, &v, failed, paths)?)
    }

    /// Whether main failed then as this red does.
    pub fn like(repo: &Repo, tree: &str, failed: &[String], sig: &str) -> Result<bool> {
        let v = kv(repo, KEY)?;
        let tests: Vec<String> = serde_json::from_value(v["tests"].clone()).unwrap_or_default();
        Ok(v["tree"] == tree && alike(&tests, v["sig"].as_str().unwrap_or(""), failed, sig))
    }

    /// A known flake's red is kept without its tests: it proves nothing
    /// for a later red either.
    pub fn mark(repo: &Repo, tree: &str, red: &MainRed, asked: &[String]) -> Result<()> {
        let mut v = json!({"tree": tree, "at": now_i64()});
        if !red.flake() {
            v["tests"] = json!(red.tests);
            v["sig"] = json!(red.sig);
        }
        set(repo, KEY, &asking(v, &kv(repo, KEY)?, "tree", asked))
    }
}

/// Main's gate settled nothing (machine trouble, or a flake on a main that
/// was red): kv `{tree, at, n, why}`. Main is asked again after [`WAIT_MS`].
pub mod trouble {
    use super::*;
    const KEY: &str = "main_trouble";
    const WAIT_MS: i64 = 15 * 60_000;
    /// The try in a row at which waiting quietly ends.
    pub const MOST: i64 = 3;

    /// Why main is not asked yet.
    pub fn waits(repo: &Repo, tree: &str) -> Result<Option<String>> {
        let v = kv(repo, KEY)?;
        Ok(young(&v, "tree", tree, WAIT_MS).then(|| v["why"].as_str().unwrap_or("").to_string()))
    }

    /// Which try in a row the next one of `tree` is, from 1.
    pub fn count(repo: &Repo, tree: &str) -> Result<i64> {
        let v = kv(repo, KEY)?;
        Ok(if v["tree"] == tree {
            v["n"].as_i64().unwrap_or(0) + 1
        } else {
            1
        })
    }

    pub fn mark(repo: &Repo, tree: &str, n: i64, what: &str) -> Result<String> {
        let at = now_i64();
        let why = format!(
            "main's own gate did not settle whether main is red ({}); nobody is charged, and \
             main is gated again after {}",
            crate::output::line(what, 200),
            crate::holds::clock(at + WAIT_MS)
        );
        let v = json!({"tree": tree, "at": at, "n": n, "why": why});
        set(repo, KEY, &v)?;
        Ok(why)
    }

    pub fn clear(repo: &Repo) -> Result<()> {
        set(repo, KEY, &Value::Null)
    }
}

//! What a red gate says, and whose fault it was (the 2026-12-02 incidents:
//! OPS-100-68's size gate and APP-6-10's compile error after a clean merge
//! went to the owner as "gate red (exit 1)").
//!
//! The diagnosis is read from the gate's own output, which already names
//! it: a step line `FAIL <step> (...)`, a block `=== <step>: FAIL ...` with
//! the step's output, or the gate's `failed-steps.txt` in
//! `GATE_RESULTS_DIR`. From the failing step's output aiq keeps its first
//! error lines (shortened, with the gate worktree's path taken out).
//!
//! The class decides what happens next:
//! - **branch**: a build or compile error, a size or lint gate, a failing
//!   test: rework for the builder, with the step and the error in the
//!   reason. Only the same failure again goes to the owner;
//! - **environment**: the machine, not the change (LocalDB or SQL Server not
//!   starting, a refused connection, a full disk, memory running out): the issue
//!   stays in review and is gated again later, never charged;
//! - **flake**: every failing test is one that failed before on a tree that
//!   later passed: gated again, never charged;
//! - **others**: the tracker check (`ait check`) failed on other issues
//!   only, none of the ones in the gate (DOC-9-10, 2026-12-03: `ait check:
//!   DONE_NOT_MERGED APP-102-56`, an issue closed by hand): not charged,
//!   gated again later, like the environment;
//! - **suspect**: every failing test passed on main's recent green gates
//!   and the change touches no file named after its test class: gated once
//!   more at once, not charged; the same red again is the branch's. Only a
//!   suspect whose retry on the same commit passed counts as a flake: one
//!   that did so on two different issues with the same failure text raises
//!   a "possibly flaky" notice (the door test that failed on DOC-9-10 and
//!   APP-9-03). Two branches that each broke a test reading the whole tree
//!   fail their retries too, so they never raise it (2026-12-06). A red whose failing step names a path the change
//!   touched is never a suspect or a flake: it is the branch's (a test that
//!   reads the whole tree failed on a file each branch added, 2026-12-07);
//! - **hung**: the gate used no CPU for `gate_hang_minutes` and aiq stopped
//!   it: gated again at once, never charged; a second hang on the same tip
//!   waits like the environment and asks the owner;
//! - **timeout**: stopped at `gate_timeout_minutes` with no failing step or
//!   test named: gated once more, alone, not charged; the same merged tree
//!   running out of time again is the branch's ([`crate::timeout`]).

use crate::config::Repo;
use crate::db::{self, Db};
pub use crate::diagnose::{Diagnosis, diagnose};
use crate::error::Result;
use crate::events::{self, now_i64};
use rusqlite::params;
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Class {
    Branch,
    Environment(String),
    /// Every failing test is a known flake: the tests and the red's
    /// failure text folded ([`signature`]).
    Flake(Vec<String>, String),
    /// The tracker check failed on other issues only (named here).
    Others(String),
    /// Tests that pass on main and that the change does not touch, and the
    /// red's failure text folded ([`signature`]).
    Suspect(Vec<String>, String),
    /// Every failing test fails most of the project's gates
    /// ([`crate::broken`]): the gate's to fix, not the change's.
    Broken(Vec<String>),
    /// The gate used no CPU for `gate_hang_minutes` and was stopped.
    Hung,
    /// Stopped at its time limit (minutes) with no failing step or test
    /// named ([`crate::timeout`]).
    TimedOut(u64),
}

/// Whose fault the red was. `flaky` lists tests known to fail and then
/// pass on the same tree.
#[cfg(test)]
pub fn classify(d: &Diagnosis, failed: &[String], flaky: &[String], timed_out: bool) -> Class {
    classify_with(d, failed, flaky, timed_out, &[], None)
}

/// [`classify`] with the project's `environment_words` and the machine
/// fault the gate itself reported (`environment.txt`), which comes first.
pub fn classify_with(
    d: &Diagnosis,
    failed: &[String],
    flaky: &[String],
    timed_out: bool,
    words: &[String],
    reported: Option<&str>,
) -> Class {
    if let Some(why) = reported {
        return Class::Environment(format!("the gate reported a machine fault: {why}"));
    }
    if let Some(what) = d.machine {
        return Class::Environment(format!("the machine ran {what} during the gate"));
    }
    let text = format!("{} {}", d.step.as_deref().unwrap_or(""), d.errors.join(" ")).to_lowercase();
    if let Some(p) = crate::redwords::ENVIRONMENT
        .iter()
        .map(|w| w.to_string())
        .chain(words.iter().cloned())
        .find(|p| text.contains(p.as_str()))
    {
        return Class::Environment(format!("the gate's output mentions \"{p}\""));
    }
    if failed.is_empty()
        && let Some(w) = crate::redwords::NOT_RUN.iter().find(|w| text.contains(*w))
    {
        return Class::Environment(format!(
            "no test failed, but the gate says tests did not run (\"{w}\")"
        ));
    }
    if !timed_out && !failed.is_empty() && failed.iter().all(|t| flaky.contains(t)) {
        return Class::Flake(failed.to_vec(), signature(&d.errors));
    }
    Class::Branch
}

pub fn class_name(c: &Class) -> &'static str {
    match c {
        Class::Branch => "branch",
        Class::Environment(_) => "environment",
        Class::Flake(..) => "flake",
        Class::Others(_) => "others",
        Class::Suspect(..) => "suspect",
        Class::Broken(_) => "broken",
        Class::Hung => "hung",
        Class::TimedOut(_) => "timeout",
    }
}

/// The issues a failing tracker check names, when it names only issues
/// outside the gate (`members`). The step is the one whose name has
/// `ait check` in it.
pub fn others(d: &Diagnosis, members: &[String]) -> Option<String> {
    let step = d.step.as_deref()?.to_lowercase();
    if !step.contains("ait check") {
        return None;
    }
    let mut ids: Vec<String> = Vec::new();
    for e in &d.errors {
        for id in crate::waits::issue_ids(e) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    (!ids.is_empty() && ids.iter().all(|i| !members.contains(i))).then(|| {
        format!(
            "the tracker check failed on {} only, not on an issue in this gate",
            ids.join(", ")
        )
    })
}

/// Every failing test passed on main's recent green gates and is not one
/// the change touches (`main_passed` holds only such tests).
pub fn suspect(failed: &[String], main_passed: &[String], timed_out: bool) -> bool {
    !timed_out && !failed.is_empty() && failed.iter().all(|t| main_passed.contains(t))
}

/// The first path in `changed` (the change's files) that the failing
/// step's `evidence` lines name, case-blind, as a whole path: not inside a
/// longer one (`xsrc/a.cs`, `other/src/a.cs`, `src/a.cs.bak`); a position
/// after it (`:42`, `(42,3)`) is fine. A bare file name does not count.
pub fn names_changed(evidence: &[String], changed: &[String]) -> Option<String> {
    let part = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let lines: Vec<String> = evidence
        .iter()
        .map(|l| l.replace('\\', "/").to_lowercase())
        .collect();
    changed
        .iter()
        .filter(|p| p.contains('/') || p.contains('.'))
        .find(|p| {
            let want = p.replace('\\', "/").to_lowercase();
            lines.iter().any(|l| {
                l.match_indices(&want).any(|(i, _)| {
                    let before = l[..i].chars().next_back();
                    let mut rest = l[i + want.len()..].chars();
                    // `a.cs.` ending a sentence is the path; `a.cs.bak` is not.
                    let longer = match rest.next() {
                        Some('.') => rest.next().is_some_and(part),
                        Some(c) => part(c) || c == '/',
                        None => false,
                    };
                    !before.is_some_and(|c| part(c) || c == '.' || c == '/') && !longer
                })
            })
        })
        .cloned()
}

/// A red's failure text as compared between issues: its first error lines,
/// lower case, every number that starts a token (a count, a time, a line
/// and column) as `#`. Numbers inside a name stay (`Rule1.cs`, `CS1503`).
pub fn signature(errors: &[String]) -> String {
    let mut out = String::new();
    let mut prev = ' ';
    let mut folding = false;
    for c in errors.join("\n").to_lowercase().chars() {
        if c.is_ascii_digit() && (folding || !(prev.is_alphanumeric() || prev == '_')) {
            if !folding {
                out.push('#');
            }
            folding = true;
        } else {
            out.push(c);
            folding = false;
        }
        prev = c;
    }
    out
}

/// `gate red at Size gate: SIZE GATE: grew: ... (exit 1)`: the reason a
/// builder and the owner read. Failing tests are named after the step.
pub fn red_text(d: &Diagnosis, code: Option<i32>, failed: &[String], minutes: u64) -> String {
    let base = crate::gate::red_text_of(code, failed, minutes);
    let head = d.headline();
    if head.is_empty() {
        return base;
    }
    // `gate red (exit 1)` -> `gate red at <step>: <error> (exit 1)`.
    match base.strip_prefix("gate red") {
        Some(rest) if rest.starts_with(" (") => format!("gate red at {head}{rest}"),
        Some(rest) => format!("gate red at {head};{rest}"),
        None => base,
    }
}

/// The standing alarm a gate environment that keeps failing raises (kv).
pub const ALARM: &str = "gate_alarm";

pub(crate) fn env_key(id: &str) -> String {
    format!("envred:{id}")
}

/// A red that was not the branch's fault: the issue stays in review, is
/// not charged, and is gated again after a wait that doubles each time
/// (a flake at once, the environment after 15, 30, then 60 minutes). The
/// second environment red in a row raises a Needs-you alarm (the machine
/// needs the owner); the first green gate clears it. A flake that repeats
/// on the same tip is charged as the branch's after all (`None`); a hung
/// gate never is.
pub fn not_charged(
    repo: &Repo,
    id: &str,
    tip: &str,
    tree: &str,
    msg: &str,
    class: &Class,
) -> Result<Option<Value>> {
    let c = db::open()?;
    if let Class::TimedOut(limit) = class {
        return crate::timeout::retry(&c, repo, id, tree, msg, *limit);
    }
    // Any other red in between: a later timeout is a first one again.
    crate::timeout::reset(&c, &repo.project, id)?;
    let was: Value = db::kv_get(&c, &repo.project, &env_key(id))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null);
    let mut n = if was["tip"] == tip {
        was["n"].as_i64().unwrap_or(0) + 1
    } else {
        1
    };
    let flake = matches!(class, Class::Flake(..) | Class::Suspect(..));
    let suspect = match class {
        Class::Suspect(tests, sig) | Class::Flake(tests, sig) => {
            Some(json!({"tests": tests, "sig": sig}))
        }
        _ => None,
    };
    if flake && n > 1 {
        // The same tests failing the same way on the retry: the branch's.
        // A different red (the machine's before, or other tests) is a
        // first one again, once.
        let same = suspect.as_ref().is_some_and(|s| {
            s["tests"] == was["suspect"]["tests"] && s["sig"] == was["suspect"]["sig"]
        });
        if same || was["replaced"] == true {
            db::kv_set(&c, &repo.project, &env_key(id), "")?;
            return Ok(None);
        }
        n = 1;
    }
    // A hung gate is gated again at once; a second hang on the same tip
    // waits like the machine's and asks the owner, never charged.
    let wait = if flake || (*class == Class::Hung && n == 1) {
        0
    } else {
        (15 * 60_000) << (n - 1).min(2)
    };
    let until = now_i64() + wait;
    // The one free retry of a peak red on this tip, kept with the retry.
    let peak = matches!(class, Class::Environment(w) if w.starts_with(crate::gatemem::PEAK_RED))
        || (was["tip"] == tip && was["peak"] == true);
    let mut pending = json!({"tip": tip, "n": n, "until": until, "why": msg, "peak": peak});
    // A suspect or a known flake counts as a flake only once its retry, a
    // real run of this same tree, passes those tests
    // ([`crate::flaky::confirm`]); a red retry is the branch's.
    if let Class::Broken(_) = class {
        // A broken test's red leaves the issue's pending flake retry as it was.
        pending["suspect"] = was["suspect"].clone();
        pending["replaced"] = was["replaced"].clone();
    }
    if let Some(mut s) = suspect {
        s["tree"] = json!(tree);
        s["red_job"] = json!(crate::flaky::last_gate_job(&c, &repo.project)?);
        pending["suspect"] = s;
        pending["replaced"] = json!(flake && was["tip"] == tip && !was["suspect"].is_null());
    }
    // The pending retry and the cached red go together, so a restart
    // between them cannot count one red twice.
    db::write(&c, |c| {
        db::kv_set(c, &repo.project, &env_key(id), &pending.to_string())?;
        // The cached red would come back at once: the next gate runs afresh.
        c.execute(
            "DELETE FROM gates WHERE project = ?1 AND tree = ?2",
            params![repo.project, tree],
        )
        .db()?;
        Ok(())
    })?;
    let why = match class {
        Class::Environment(w) => format!("the gate's environment failed, not {id} ({w})"),
        Class::Others(w) => format!("{w}, so it is not {id}'s fault"),
        Class::Hung => format!("the gate hung, not {id}'s fault"),
        Class::Broken(t) => format!(
            "{} fails most of this project's gates: the gate's to fix, not {id}'s (Waits on me)",
            t.join(", ")
        ),
        Class::Suspect(t, _) => format!(
            "{} failed, but passes on main and {id} does not touch it: gated once more before it is charged",
            t.join(", ")
        ),
        _ => "only known flaky tests failed".to_string(),
    };
    if !flake && n >= 2 && !matches!(class, Class::Broken(_)) {
        let text = match class {
            Class::Others(w) => format!(
                "{w}, {n} times in a row on {id}: {msg}. \
                 NEXT: fix those issues in ait (`ait check`); aiq gates it again by itself"
            ),
            Class::Hung => format!(
                "the gate hung {n} times in a row on {id}: {msg}. \
                 NEXT: look at what the gate waits for (aiq gates it again by itself)"
            ),
            _ => format!(
                "the gate's environment failed {n} times in a row on {id}: {msg}. \
                 NEXT: fix the machine (aiq gates it again by itself, every hour at most)"
            ),
        };
        crate::canary::raise(&c, &repo.project, ALARM, &text, &Value::Null)?;
    }
    events::append(
        repo,
        Some(id),
        "integrate",
        "waiting",
        json!({"cause": "gate-environment", "class": class_name(class), "reason": format!("{why}: {msg}"), "retry_at": until}),
    )?;
    Ok(Some(json!({"issue": id, "state": "waiting", "gated": true,
        "cause": "gate-environment",
        "reason": format!("{why}; not charged; gated again after {}: {msg}", crate::holds::clock(until))})))
}

/// While an environment red waits out its time: the reason, for the
/// issue's `waiting` row (`None` once it is due, or the tip moved).
pub fn env_wait(repo: &Repo, id: &str, tip: &str) -> Result<Option<String>> {
    let c = db::open()?;
    let v: Value = db::kv_get(&c, &repo.project, &env_key(id))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(Value::Null);
    let until = v["until"].as_i64().unwrap_or(0);
    Ok((v["tip"] == tip && until > now_i64()).then(|| {
        format!(
            "the gate's last red was not this change's fault (not charged); gated again after {}",
            crate::holds::clock(until)
        )
    }))
}

/// A green gate: the environment works again, and a broken test that
/// fails fewer gates now is not broken any more ([`crate::broken`]).
pub fn env_clear(repo: &Repo, cfg: &crate::config::Config) -> Result<()> {
    crate::broken::refresh(repo, cfg)?;
    let c = db::open()?;
    if db::kv_get(&c, &repo.project, ALARM)?.is_some_and(|m| !m.is_empty()) {
        crate::canary::raise(&c, &repo.project, ALARM, "", &Value::Null)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnose::diagnose_text;

    const WT: &str = r"E:\W\Shop.worktrees\gate";

    // A tenant's gate log of OPS-100-68 (2026-12-01), shortened.
    const SIZE: &str = "Database: LocalDB (USE_LOCALDB_FOR_TESTS=1)
  ok     ait check (0:00)
  start  Build (Release)
  FAIL   Size gate (0:26, exit 1)
  cancel Docs checks (a step failed)

=== Size gate: FAIL; the last 80 lines of E:\\W\\logs\\Size-gate.log ===
SIZE GATE: grew: src/Web/ClientApp/src/app/cart-panel/cart-panel.component.spec.ts 2469 lines (allowed 2459)
SIZE GATE: FAIL (1 violation(s); limit 600 lines)

  Step                                         Result      Time
  Size gate                                    FAIL        0:26
GATE: FAIL (8 steps, 1 skipped)
=== Scoreboard (informational) ===
aiq: 0 passed and 0 failed tests read from 1 result folder(s)
";

    // APP-6-10's: a compile error after a merge git saw as clean.
    const BUILD: &str = "  ok     Size gate (0:16)
  FAIL   Build (Release) (0:26, exit 1)

=== Build (Release): FAIL; the last 80 lines of E:\\W\\logs\\Build-Release-.log ===
  Domain -> E:\\W\\Shop.worktrees\\gate\\src\\Domain\\bin\\Release\\net9.0\\Shop.Domain.dll
E:\\W\\Shop.worktrees\\gate\\src\\Application\\Orders\\Pricing\\DiscountRules.cs(62,21): error CS1503: Argument 5: cannot convert from 'int' to 'Order?' [E:\\W\\Shop.worktrees\\gate\\src\\Application\\Application.csproj]
Build FAILED.
E:\\W\\Shop.worktrees\\gate\\src\\Application\\Orders\\Pricing\\DiscountRules.cs(62,21): error CS1503: Argument 5: cannot convert from 'int' to 'Order?' [E:\\W\\Shop.worktrees\\gate\\src\\Application\\Application.csproj]
    0 Warning(s)
";

    #[test]
    fn a_size_gate_red_is_the_branch_with_its_step_and_line() {
        let d = diagnose_text(SIZE, None, WT);
        assert_eq!(d.step.as_deref(), Some("Size gate"));
        assert!(
            d.errors[0].starts_with("SIZE GATE: grew: src/Web/"),
            "{:?}",
            d.errors
        );
        assert_eq!(classify(&d, &[], &[], false), Class::Branch);
        let t = red_text(&d, Some(1), &[], 60);
        assert!(
            t.starts_with("gate red at Size gate: SIZE GATE: grew:"),
            "{t}"
        );
        assert!(t.ends_with("(exit 1)"), "{t}");
    }

    #[test]
    fn a_compile_red_after_a_clean_merge_names_the_file_and_error() {
        let d = diagnose_text(BUILD, None, WT);
        assert_eq!(d.step.as_deref(), Some("Build (Release)"));
        assert_eq!(d.errors.len(), 1, "duplicates are dropped: {:?}", d.errors);
        assert_eq!(
            d.errors[0],
            "src/Application/Orders/Pricing/DiscountRules.cs(62,21): error CS1503: Argument 5: cannot convert from 'int' to 'Order?'"
        );
        assert_eq!(classify(&d, &[], &[], false), Class::Branch);
    }

    #[test]
    fn tests_that_never_ran_are_the_environment_only_with_no_failed_test() {
        let log = "  FAIL   Test (Functional) (0:40, exit 1)\n\n=== Test (Functional): FAIL; the last lines ===\nNotExecuted Startup.TimesItsPhases\n";
        let d = diagnose_text(log, None, WT);
        assert!(matches!(
            classify(&d, &[], &[], false),
            Class::Environment(_)
        ));
        // A test that failed is a red of its own, whatever else is said.
        assert_eq!(
            classify(&d, &["Cart.Adds".into()], &[], false),
            Class::Branch
        );
    }

    #[test]
    fn a_localdb_red_is_the_environment() {
        let log = "  FAIL   Test (Application) (1:02, exit 1)\n\n=== Test (Application): FAIL; the last lines ===\nSystem.Data.SqlClient.SqlException: A network-related or instance-specific error occurred while establishing a connection to SQL Server. (provider: SQL Network Interfaces, error: 50 - Local Database Runtime error occurred. Cannot create an automatic instance.)\n";
        let d = diagnose_text(log, None, WT);
        assert!(matches!(
            classify(&d, &["Some.Test".into()], &[], false),
            Class::Environment(_)
        ));
    }

    #[test]
    fn a_red_test_that_quotes_a_rate_limit_is_the_branch() {
        let log = "  FAIL   Test (Application) (1:02, exit 1)\n\n=== Test (Application): FAIL; the last lines ===\nAssert.Equal() Failure: expected \"API Error: 429 rate limit\", got \"You've hit your usage limit reached\"\n";
        let d = diagnose_text(log, None, WT);
        assert_eq!(
            classify(&d, &["Auth.Login_PastTheLimit_Gets429".into()], &[], false),
            Class::Branch
        );
    }

    #[test]
    fn a_known_flake_is_not_the_branch() {
        let log = "  FAIL   Test (Web) (2:10, exit 1)\n";
        let d = diagnose_text(log, None, WT);
        let flaky = vec!["Checkout.Door_Pay".to_string()];
        assert_eq!(
            classify(&d, &["Checkout.Door_Pay".into()], &flaky, false),
            Class::Flake(vec!["Checkout.Door_Pay".into()], signature(&d.errors))
        );
        assert_eq!(
            classify(
                &d,
                &["Checkout.Door_Pay".into(), "Other.T".into()],
                &flaky,
                false
            ),
            Class::Branch
        );
    }

    #[test]
    fn a_gate_that_names_nothing_keeps_the_old_reason() {
        let d = diagnose_text("something broke\n", None, WT);
        assert_eq!(d.step, None);
        assert_eq!(red_text(&d, Some(1), &[], 60), "gate red (exit 1)");
        let listed = diagnose_text("", Some("Lint".into()), WT);
        assert_eq!(listed.step.as_deref(), Some("Lint"));
    }

    #[test]
    fn a_tracker_check_on_other_issues_is_not_the_branchs() {
        // DOC-9-10's red on 2026-12-03, as a tenant's gate prints it.
        let log = "  FAIL   ait check (0:01, exit 1)\n=== ait check: FAIL ===\n\
                   DONE_NOT_MERGED APP-102-56 is done but not merged\n";
        let d = diagnose_text(log, None, WT);
        let own = vec!["DOC-9-10".to_string()];
        let why = others(&d, &own).unwrap();
        assert!(why.contains("APP-102-56 only"), "{why}");
        // Naming an issue in the gate, it is the branch's after all.
        assert_eq!(others(&d, &["APP-102-56".to_string()]), None);
        // Another step naming an issue is not the tracker check.
        let d = diagnose_text("  FAIL   Build (0:20, exit 1)\nerror APP-1-01\n", None, WT);
        assert_eq!(others(&d, &own), None);
        assert!(suspect(&["A.B".into()], &["A.B".into()], false));
        assert!(!suspect(
            &["A.B".into(), "C.D".into()],
            &["A.B".into()],
            false
        ));
    }

    #[test]
    fn a_failure_naming_a_changed_file_is_found_as_a_whole_path() {
        let changed = vec!["src/Shop/Cart.cs".to_string(), "README".to_string()];
        let out = |l: &str| vec![l.to_string()];
        let hit = |l: &str| names_changed(&out(l), &changed);
        assert_eq!(
            hit("new violation: src/Shop/Cart.cs has 1, the allowlist 0").as_deref(),
            Some("src/Shop/Cart.cs")
        );
        // Windows separators and case, the worktree already taken out.
        assert!(hit(r"error at SRC\shop\Cart.cs(12,3).").is_some());
        assert!(hit("see src/Shop/Cart.cs.").is_some());
        // Not inside a longer name, and a bare name without a dot or slash
        // never counts.
        assert_eq!(hit("src/Shop/Cart.cs.bak is stale"), None);
        assert_eq!(hit("xsrc/Shop/Cart.cs failed"), None);
        assert_eq!(hit("other/src/Shop/Cart.cs failed"), None);
        assert!(hit("src/Shop/Cart.cs:42: error: comment holds a TODO marker").is_some());
        // The diagnosis reads only failure lines, not progress lines.
        let d = diagnose_text(
            "  FAIL   Test (Unit) (0:40, exit 1)\n=== Test (Unit): FAIL; the last lines ===\n\
             compiled src/Shop/Cart.cs\nerror: Rules.Doors failed: expected 3\n",
            None,
            WT,
        );
        assert_eq!(
            names_changed(&d.evidence, &changed),
            None,
            "{:?}",
            d.evidence
        );
        assert_eq!(hit("Cart.cs failed"), None);
        assert_eq!(hit("see the README"), None);
        // The failing step's diagnosis keeps its whole output for this.
        let log = "  FAIL   Test (Unit) (0:40, exit 1)\n=== Test (Unit): FAIL; the last lines ===\n\
                   E:\\W\\Shop.worktrees\\gate\\src\\Shop\\Cart.cs: new violation\n";
        let d = diagnose_text(log, None, WT);
        assert!(
            names_changed(&d.evidence, &changed).is_some(),
            "{:?}",
            d.evidence
        );
    }

    #[test]
    fn the_same_failure_folds_its_numbers_and_another_does_not_match() {
        let a = signature(&["Expected 3, Actual 4 (0:41)".to_string()]);
        let b = signature(&["Expected 12, Actual 40 (1:02)".to_string()]);
        assert_eq!(a, b);
        assert_eq!(a, "expected #, actual # (#:#)");
        let c = signature(&["TimeoutException: no answer".to_string()]);
        assert_ne!(a, c);
        // Names and error codes keep their numbers.
        assert_ne!(
            signature(&["error CS1503 in Rule1.cs(4,2)".to_string()]),
            signature(&["error CS1061 in Rule2.cs(4,2)".to_string()])
        );
    }
}

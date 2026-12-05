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
//!   more at once, not charged; the same red again is the branch's. A test
//!   that is a suspect on two different issues raises a "possibly flaky"
//!   notice (the door test that failed on DOC-9-10 and APP-9-03);
//! - **hung**: the gate used no CPU for `gate_hang_minutes` and aiq stopped
//!   it: gated again at once, never charged; a second hang on the same tip
//!   waits like the environment and asks the owner;
//! - **timeout**: stopped at `gate_timeout_minutes` with no failing step or
//!   test named: gated once more, alone, not charged; the same merged tree
//!   running out of time again is the branch's ([`crate::timeout`]).

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use crate::events::{self, now_i64};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Class {
    Branch,
    Environment(String),
    Flake,
    /// The tracker check failed on other issues only (named here).
    Others(String),
    /// Tests that pass on main and that the change does not touch.
    Suspect(Vec<String>),
    /// The gate used no CPU for `gate_hang_minutes` and was stopped.
    Hung,
    /// Stopped at its time limit (minutes) with no failing step or test
    /// named ([`crate::timeout`]).
    TimedOut(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    /// The first step that failed, when the gate named one.
    pub step: Option<String>,
    /// Its first error lines (at most three).
    pub errors: Vec<String>,
    /// What the runtime or the OS said ran out (memory), when the step's
    /// own output says so ([`crate::redwords::out_of_memory`]).
    pub machine: Option<&'static str>,
}

impl Diagnosis {
    /// `Size gate: SIZE GATE: grew: x.ts 2469 lines (allowed 2459)`, or
    /// empty when the gate named nothing.
    pub fn headline(&self) -> String {
        match (&self.step, self.errors.first()) {
            (Some(s), Some(e)) => format!("{s}: {e}"),
            (Some(s), None) => s.clone(),
            (None, Some(e)) => e.clone(),
            (None, None) => String::new(),
        }
    }
}

fn norm(s: &str) -> String {
    s.replace('\\', "/")
}

fn shorten(line: &str, strip: &str) -> String {
    let mut l = norm(line.trim());
    let strip = norm(strip).trim_end_matches('/').to_string();
    if !strip.is_empty() {
        // Paths are case-blind on Windows.
        while let Some(i) = l.to_lowercase().find(&strip.to_lowercase()) {
            let end = (i + strip.len() + 1).min(l.len());
            l.replace_range(i..end, "");
        }
    }
    // A trailing `[...project file]` adds nothing a builder needs.
    if l.ends_with(']')
        && let Some(i) = l.rfind(" [")
    {
        l.truncate(i);
    }
    crate::output::line(&l, 240)
}

/// The step a `FAIL <step> (...)` line names.
fn fail_step(line: &str) -> Option<String> {
    let rest = line.trim().strip_prefix("FAIL")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim();
    // `Build (Release) (0:26, exit 1)`: the last group, when it holds the
    // time or the exit code, is not part of the name.
    let name = match rest.rfind(" (") {
        Some(i) if rest[i..].chars().any(|c| c.is_ascii_digit()) => &rest[..i],
        _ => rest,
    }
    .trim();
    (!name.is_empty() && !name.contains(':')).then(|| name.to_string())
}

/// Reads the gate's log (and `failed-steps.txt` beside its results) for the
/// failing step and its first errors. `strip` is the gate worktree's path.
pub fn diagnose(log: &Path, results: Option<&Path>, strip: &str) -> Diagnosis {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let listed = results
        .and_then(|r| std::fs::read_to_string(r.join("failed-steps.txt")).ok())
        .and_then(|t| {
            t.lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_string)
        });
    diagnose_text(&text, listed, strip)
}

pub fn diagnose_text(text: &str, listed: Option<String>, strip: &str) -> Diagnosis {
    let lines: Vec<&str> = text.lines().collect();
    let step = listed.or_else(|| lines.iter().find_map(|l| fail_step(l)));
    // The step's own block, else the whole log.
    let block: Vec<&str> = step
        .as_ref()
        .and_then(|s| {
            let head = format!("=== {s}: FAIL");
            let at = lines
                .iter()
                .position(|l| l.trim_start().starts_with(&head))?;
            Some(
                lines[at + 1..]
                    .iter()
                    .take_while(|l| !l.trim_start().starts_with("=== "))
                    .copied()
                    .collect(),
            )
        })
        .unwrap_or_else(|| lines.clone());
    let is_error = |l: &str| {
        let low = l.to_lowercase();
        (low.contains("error") && !low.contains("0 error"))
            || low.contains("fail:")
            || low.contains("grew:")
            || low.contains("violation")
            || low.contains("exception")
    };
    let mut errors: Vec<String> = Vec::new();
    // Memory running out comes first: it explains whatever follows.
    let machine = crate::redwords::out_of_memory(&block).map(|(what, line)| {
        errors.push(shorten(&line, strip));
        what
    });
    for l in block.iter().filter(|l| is_error(l)) {
        let s = shorten(l, strip);
        if !s.is_empty() && !errors.contains(&s) {
            errors.push(s);
        }
        if errors.len() >= 3 {
            break;
        }
    }
    if errors.is_empty() && step.is_some() {
        errors = block
            .iter()
            .map(|l| shorten(l, strip))
            .filter(|l| !l.is_empty())
            .take(2)
            .collect();
    }
    Diagnosis {
        step,
        errors,
        machine,
    }
}

/// Whose fault the red was. `flaky` lists tests known to fail and then
/// pass on the same tree.
pub fn classify(d: &Diagnosis, failed: &[String], flaky: &[String], timed_out: bool) -> Class {
    if let Some(what) = d.machine {
        return Class::Environment(format!("the machine ran {what} during the gate"));
    }
    let text = format!("{} {}", d.step.as_deref().unwrap_or(""), d.errors.join(" ")).to_lowercase();
    if let Some(p) = crate::redwords::ENVIRONMENT
        .iter()
        .find(|p| text.contains(*p))
    {
        return Class::Environment(format!("the gate's output mentions \"{p}\""));
    }
    if !timed_out && !failed.is_empty() && failed.iter().all(|t| flaky.contains(t)) {
        return Class::Flake;
    }
    Class::Branch
}

pub fn class_name(c: &Class) -> &'static str {
    match c {
        Class::Branch => "branch",
        Class::Environment(_) => "environment",
        Class::Flake => "flake",
        Class::Others(_) => "others",
        Class::Suspect(_) => "suspect",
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

/// The notice a test that is a suspect on two issues raises.
pub const FLAKY: &str = "flaky_notice";

/// Records the suspect tests of `id`'s red; a test that is now a suspect
/// on `flaky_issues` issues (2 unless the cfg says) raises the "possibly
/// flaky" notice, shown for `flaky_notice_days` (3).
fn remember_suspects(
    c: &rusqlite::Connection,
    cfg: &Config,
    project: &str,
    id: &str,
    tests: &[String],
) -> Result<()> {
    let issues = cfg.num("flaky_issues")?.max(1) as usize;
    let days = cfg.num("flaky_notice_days")? as i64;
    let mut seen: serde_json::Map<String, Value> = db::kv_get(c, project, "suspect_tests")?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    let mut flagged = Vec::new();
    for t in tests {
        let list = seen.entry(t.clone()).or_insert_with(|| json!([]));
        if let Some(a) = list.as_array_mut() {
            if !a.iter().any(|x| x == id) {
                a.push(json!(id));
            }
            if a.len() >= issues {
                let on: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
                flagged.push(format!("{t} (failed on {})", on.join(" and ")));
            }
        }
    }
    db::kv_set(
        c,
        project,
        "suspect_tests",
        &Value::Object(seen).to_string(),
    )?;
    if !flagged.is_empty() {
        let text = format!(
            "possibly flaky: {}; each passes on main and none of those changes touched it. \
             NEXT: look at the test (aiq gates such reds once more before charging them)",
            flagged.join("; ")
        );
        crate::canary::raise(c, project, FLAKY, &text, &Value::Null)?;
        // A notice, not a stop: it shows for a few days.
        db::kv_set(
            c,
            project,
            &format!("{FLAKY}_until"),
            &(now_i64() + days * 24 * 3_600_000).to_string(),
        )?;
    }
    Ok(())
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

fn env_key(id: &str) -> String {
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
    cfg: &Config,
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
    let n = if was["tip"] == tip {
        was["n"].as_i64().unwrap_or(0) + 1
    } else {
        1
    };
    if let Class::Suspect(tests) = class {
        remember_suspects(&c, cfg, &repo.project, id, tests)?;
    }
    let flake = matches!(class, Class::Flake | Class::Suspect(_));
    if flake && n > 1 {
        db::kv_set(&c, &repo.project, &env_key(id), "")?;
        return Ok(None);
    }
    // A hung gate is gated again at once; a second hang on the same tip
    // waits like the machine's and asks the owner, never charged.
    let wait = if flake || (*class == Class::Hung && n == 1) {
        0
    } else {
        (15 * 60_000) << (n - 1).min(2)
    };
    let until = now_i64() + wait;
    db::kv_set(
        &c,
        &repo.project,
        &env_key(id),
        &json!({"tip": tip, "n": n, "until": until, "why": msg}).to_string(),
    )?;
    // The cached red would come back at once: the next gate runs afresh.
    c.execute(
        "DELETE FROM gates WHERE project = ?1 AND tree = ?2",
        params![repo.project, tree],
    )
    .db()?;
    let why = match class {
        Class::Environment(w) => format!("the gate's environment failed, not {id} ({w})"),
        Class::Others(w) => format!("{w}, so it is not {id}'s fault"),
        Class::Hung => format!("the gate hung, not {id}'s fault"),
        Class::Suspect(t) => format!(
            "{} failed, but passes on main and {id} does not touch it: gated once more before it is charged",
            t.join(", ")
        ),
        _ => "only known flaky tests failed".to_string(),
    };
    if !flake && n >= 2 {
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

/// A green gate: the environment works again.
pub fn env_clear(repo: &Repo) -> Result<()> {
    let c = db::open()?;
    if db::kv_get(&c, &repo.project, ALARM)?.is_some_and(|m| !m.is_empty()) {
        crate::canary::raise(&c, &repo.project, ALARM, "", &Value::Null)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
            Class::Flake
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
}

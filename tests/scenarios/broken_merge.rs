//! A refine job's word that the merge does not build counts only with a
//! file and its error; anything less goes to the gate, which builds it.

use crate::common::{self, T};

/// An issue whose change conflicts with main on `shared.txt`; the refine
/// job resolves it and ends with `said`.
fn conflicted(name: &str, said: &str) -> (T, String) {
    let t = T::tenant(name);
    t.with_engine("workers = 1\nneeds_you_max = 100\nframe_when_idle = off\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!(
            "build sleep 20\nrefine write shared.txt from main and from A\nrefine say {said}\n"
        ),
    )
    .unwrap();
    let files = [("shared.txt", "from A\n"), ("extra.txt", "x\n")];
    let (a, _) = t.reviewed("A", &files, &["test:A.Works"]);
    t.write("shared.txt", "from main\n");
    t.git(&["add", "shared.txt"]);
    t.git(&["commit", "-qm", "main changes shared.txt"]);
    (t, a)
}

#[test]
fn a_merge_no_one_saw_break_is_gated_and_lands() {
    // 6 of 10 broken-merge refusals were of merges the job had said it saw
    // no break in (2026-12-22): this line, and "BROKEN: none".
    let (t, a) = conflicted(
        "unproven",
        "I found nothing that shows the merge fails to build, so there is no BROKEN: line.",
    );
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    let notes = t.issue(&a)["notes"].to_string();
    assert!(!notes.contains("finish refused"), "{notes}");
    assert_eq!(t.read("shared.txt"), "from main and from A\n");
}

#[test]
fn a_broken_line_without_a_file_is_kept_but_never_refuses() {
    let (t, a) = conflicted("brokennone", "BROKEN: not determined (build not run)");
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    let resolved = t.events(&a, "refine", "resolved");
    assert_eq!(
        resolved[0]["unproven"], "not determined (build not run)",
        "{resolved:?}"
    );
}

#[test]
fn a_named_file_and_error_goes_back_without_a_gate() {
    let (t, a) = conflicted(
        "brokenfile",
        "BROKEN: shared.txt(1,1): error X1: no such name",
    );
    t.tick_until(&[], |_| !t.events(&a, "refine", "broken").is_empty());
    let notes = t.issue(&a)["notes"].to_string();
    assert!(notes.contains("finish refused [broken-merge]"), "{notes}");
    assert!(notes.contains("error X1: no such name"), "{notes}");
    assert!(t.gate_calls().is_empty(), "{:?}", t.gate_calls());
}

/// [`conflicted`] (the change also adds `extra.txt`), with a quick check
/// (`pregate`) that follows `check` and a `recheck` that follows `on_main`.
fn checked(name: &str, check: &str, on_main: &str) -> (T, String) {
    let (t, a) = conflicted(name, "merged");
    let exe = common::testgate();
    let line = |f: &str| format!("\"{}\" \"{}\"", exe.display(), t.dir.join(f).display());
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(&format!(
        "pregate = {}\nrecheck = {}\n",
        line("check.ctl"),
        line("recheck.ctl")
    ));
    std::fs::write(t.cfg(), cfg).unwrap();
    std::fs::write(t.dir.join("check.ctl"), check).unwrap();
    std::fs::write(t.dir.join("recheck.ctl"), on_main).unwrap();
    (t, a)
}

fn checks(t: &T) -> usize {
    std::fs::read_to_string(t.dir.join("check.ctl.calls"))
        .unwrap_or_default()
        .lines()
        .count()
}

/// The merges refine jobs made that are on main.
fn merges(t: &T) -> usize {
    let log = t.git(&["log", "--format=%s", "main"]);
    log.lines()
        .filter(|l| l.contains("(aiq refine job"))
        .count()
}

/// One tick whose output is not read: on Windows a check that keeps running
/// holds the pipes open. Its exit code.
fn ticked(t: &T, env: &[(&str, &str)]) -> Option<i32> {
    let c = t.cfg().to_string_lossy().to_string();
    t.aiq_cmd(&t.repo, &["tick", "--config", &c], env)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .code()
}

#[test]
fn a_resolved_conflict_that_fails_the_quick_check_goes_back_without_a_gate() {
    let red = "redwith extra.txt Merge.Breaks\n";
    let (t, a) = checked("checkedred", red, red);
    t.tick_until(&[], |_| !t.events(&a, "refine", "broken").is_empty());
    let notes = t.issue(&a)["notes"].to_string();
    assert!(notes.contains("finish refused [broken-merge]"), "{notes}");
    assert!(notes.contains("Merge.Breaks"), "{notes}");
    assert!(t.gate_calls().is_empty(), "{:?}", t.gate_calls());
}

#[test]
fn nothing_lands_a_resolved_conflict_before_its_check_is_over() {
    let (t, a) = checked("checkedwait", "", "");
    let go = t.dir.join("go.txt");
    std::fs::write(
        t.dir.join("check.ctl"),
        format!("waitfile {}\n", go.display()),
    )
    .unwrap();
    // aiq is killed right after the merge is committed.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let env = [("AIQ_FAULT", "after_refine_commit")];
    while ticked(&t, &env) != Some(9) {
        assert!(std::time::Instant::now() < until, "no refine job ended");
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    while checks(&t) == 0 {
        assert!(std::time::Instant::now() < until, "no check began");
        ticked(&t, &[]);
    }
    ticked(&t, &[]);
    let o = t.aiq_cfg(&["land-now", &a]);
    assert_ne!(o.code, 0, "{}", o.stdout);
    assert!(
        o.stdout.contains("aiq checks the conflict it resolved"),
        "{}",
        o.stdout
    );
    assert!(t.gate_calls().is_empty(), "{:?}", t.gate_calls());
    std::fs::write(&go, "").unwrap();
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    assert_eq!((merges(&t), checks(&t)), (1, 1));
    assert_eq!(t.gate_calls().len(), 1);
}

#[test]
fn the_same_commit_submitted_again_does_not_inherit_a_resolved_conflict() {
    let (t, a) = checked("checkedagain", "", "");
    let go = t.dir.join("go.txt");
    let wait = format!("waitfile {}\n", go.display());
    std::fs::write(t.dir.join("check.ctl"), wait).unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while checks(&t) == 0 {
        assert!(std::time::Instant::now() < until, "no check began");
        ticked(&t, &[]);
    }
    let first = t.git(&["rev-parse", &format!("task/{a}^1")]);
    #[rustfmt::skip]
    t.ait_ok(&["state", &a, "ready", "--reason", "submitted anew", "--force"]);
    t.submit(&a, &first, &["test:A.Ok"]);
    std::fs::write(&go, "").unwrap();
    t.tick_until(&[], |o| {
        o.stdout
            .contains("the issue was submitted again or left review meanwhile")
    });
    assert_eq!(merges(&t), 0);
    assert!(t.events(&a, "refine", "resolved").is_empty());
}

#[test]
fn a_lost_check_of_a_resolved_conflict_runs_once_more() {
    let (t, a) = checked("checkedlost", "", "");
    t.tick_until(&[("AIQ_FAULT", "in_check")], |o| {
        o.stdout.contains("its check stopped without a result")
    });
    assert_eq!(checks(&t), 0);
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    assert_eq!((checks(&t), t.gate_calls().len()), (1, 1));
}

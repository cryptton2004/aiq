//! The tick only decides: a job's checkout (and a review's brief, which
//! reads it) is made by the job's own worker, and a scratch checkout goes
//! with its worker, so no git checkout ever holds the tick.

use crate::common::T;

fn job(t: &T, kind: &str) -> (String, serde_json::Value) {
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let (s, d): (String, String) = db
        .query_row(
            "SELECT state, data FROM jobs WHERE kind = ?1 ORDER BY id LIMIT 1",
            [kind],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap_or_default();
    (s, serde_json::from_str(&d).unwrap_or_default())
}

fn wait_for(what: &str, ok: impl Fn() -> bool) {
    let start = std::time::Instant::now();
    while !ok() {
        assert!(start.elapsed().as_secs() < 30, "{what} never happened");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[test]
fn a_checkout_that_fails_in_its_worker_is_aiqs_not_the_works() {
    // A checkout in the tick held every project for minutes while a gate
    // ran (2026-12-18). The worker makes it now; when it cannot, the job
    // is lost to aiq: never charged, and the engine never ran.
    let t = T::tenant("preparefail");
    let fast = [("AIQ_TEST_MINUTE_MS", "300")];
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    let id = t.ready("Cart", "the cart adds tax");
    // A plain file where the task worktree goes: `git worktree add` fails.
    let spot = t.dir.join("demo.worktrees").join(format!("task-{id}"));
    std::fs::create_dir_all(spot.parent().unwrap()).unwrap();
    std::fs::write(&spot, "in the way\n").unwrap();
    let o = t.aiq_env(&["tick"], &fast);
    let started = o.json["workers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["issue"] == id.as_str() && r["state"] == "started");
    assert!(started, "the tick only starts it: {}", o.stdout);
    wait_for("the prepare error", || {
        job(&t, "build").1["prepare_error"].is_string()
    });
    let (_, d) = job(&t, "build");
    assert!(
        d["prepare_error"]
            .as_str()
            .unwrap()
            .contains("could not prepare"),
        "{d}"
    );
    // Found gone, it is aiq's fault: no stop, no engine run.
    t.tick_until(&fast, |_| job(&t, "build").1["aiq_error"].is_string());
    assert!(t.engine_calls().is_empty());
    let stops = t.events(&id, "build", "refused");
    assert!(stops.is_empty(), "{stops:?}");
    std::fs::remove_file(&spot).unwrap();
    t.ait_ok(&["state", &id, "dropped", "--reason", "test", "--force"]);
}

#[test]
fn a_review_checkout_is_made_and_removed_by_its_worker() {
    let t = T::tenant("preparereview");
    let go = t.dir.join("go");
    t.with_engine("workers = 1\n");
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!(
            "build write a.txt alpha\nbuild commit\nbuild check test:Read.Works\n\
             verify waitfile {}\nverify verdict pass\n",
            go.display()
        ),
    )
    .unwrap();
    let a = t.ready("Add a", "a is there");
    // The tick only starts the job; its worker makes the checkout.
    t.tick_until(&[], |_| !job(&t, "verify").0.is_empty());
    let (_, d) = job(&t, "verify");
    let dir = std::path::PathBuf::from(d["dir"].as_str().unwrap());
    // The worker checked it out and wrote the brief that reads it.
    wait_for("the review checkout", || {
        let (s, d) = job(&t, "verify");
        assert!(s == "starting" || s == "running", "verify job is {s}: {d}");
        dir.join("a.txt").exists()
    });
    assert!(job(&t, "verify").1["unshown"].is_array());
    std::fs::write(&go, "").unwrap();
    wait_for("the review's end", || job(&t, "verify").0 == "exited");
    // Gone before any tick collects it.
    assert!(!dir.exists(), "{}", dir.display());
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
}

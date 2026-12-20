//! A red main's fix takes the next free slot, ahead of every other start.

use crate::common::T;

/// A flaky test turned main red and blocked integration, while other
/// work kept taking the slots its fix needed (2026-12-14).
#[test]
fn a_red_mains_fix_starts_before_a_review_takes_the_slot() {
    let t = T::tenant("redslot");
    t.with_engine("workers = 1\nneeds_you_max = 100\n");
    let go = t.dir.join("go");
    let a = t.ready("Add a", "a is there");
    let f = t.ait_ok(&["add", "APP", "Fix main", "--criteria", "main is green"])["issue"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!(
            "for {a} build waitfile {}\nfor {a} build write a.txt yes\nfor {f} build write f.txt yes\n\
             build commit\nbuild check test:Read.Works\nverify verdict pass\n",
            go.display()
        ),
    )
    .unwrap();
    t.tick_until(&[], |o| {
        o.stdout.contains("\"building\"") || o.stdout.contains("\"started\"")
    });
    // Main goes red with its fix ready while the only slot builds.
    t.ait_ok(&["state", &f, "ready"]);
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    db.execute(
        "INSERT OR REPLACE INTO kv (project, key, value) VALUES ('demo', 'main_red', ?1)",
        [serde_json::json!({"bug": f, "tests": ["Read.Works"]}).to_string()],
    )
    .unwrap();
    std::fs::write(&go, "").unwrap();
    let kinds = || -> Vec<(String, String)> {
        db.prepare("SELECT kind, COALESCE(issue, '') FROM jobs ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    t.tick_until(&[], |_| kinds().len() >= 2);
    let k = kinds();
    assert_eq!(k[1], ("build".to_string(), f.clone()), "{k:?}");
}

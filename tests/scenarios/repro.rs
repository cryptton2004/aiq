//! A red that repeats on the same change is the change's: the same tests
//! failing on a second real run of the same commit get no free retry.

use crate::common::{self, T};

fn row<'a>(o: &'a common::Out, id: &str) -> &'a serde_json::Value {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

/// A tenant whose gate fails `Door.Works` whenever `story.json` is in the
/// tree (a test that reads data, not a file named after it), after a green
/// gate on main that passed `Door.Works`.
fn data_driven(name: &str) -> T {
    let t = T::tenant(name);
    std::fs::write(t.ctl(), "redwith story.json Door.Works\n").unwrap();
    let (g, _) = t.reviewed("Green", &[("g.txt", "g\n")], &["test:Door.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert_eq!(row(&o, &g)["state"], "published", "{}", o.stdout);
    t
}

#[test]
fn a_red_that_repeats_on_the_same_change_is_charged_at_once() {
    // A change edited data a test reads; the test failed on its batch and
    // again alone, and was retried for free as a "suspect" each time
    // (2026-12-17). The second real run failing the same tests is charged.
    let t = data_driven("repro");
    let (b, _) = t.reviewed("Story", &[("story.json", "{}\n")], &["test:S.Works"]);
    let (a, _) = t.reviewed("Other", &[("o.txt", "o\n")], &["test:O.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &b);
    assert_eq!(r["cause"], "gate-red", "{}", o.stdout);
    assert_eq!(r["to"], "ready", "{}", o.stdout);
    assert!(
        r["reason"]
            .as_str()
            .unwrap()
            .contains("the same tests failed again on the same commit"),
        "{}",
        o.stdout
    );
    // Alone it read as a suspect, which would have been retried for free.
    assert_eq!(t.events(&b, "gate", "red")[0]["class"], "suspect");
    assert_eq!(row(&o, &a)["state"], "published", "{}", o.stdout);
    // Main's green, the batch, the story alone, the other alone: no retry.
    assert_eq!(t.gate_calls().len(), 4, "{:?}", t.gate_calls());
}

#[test]
fn a_peak_red_that_repeats_on_the_same_change_is_charged_at_once() {
    // The same, when the solo red ran through a memory peak, which alone
    // would get one free retry.
    let t = data_driven("repropeak");
    // The peak is read in the minute before a gate starts too, so a sample
    // just behind the clock covers the solo gate however fast it runs (one
    // a second ahead missed it on a fast Linux runner).
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    db.execute(
        "INSERT INTO samples(at_ms, project, data) VALUES (?1, '*', ?2)",
        rusqlite::params![now - 1_000, r#"{"mem": 97, "commit_free_mb": 9000}"#],
    )
    .unwrap();
    let (b, _) = t.reviewed("Story", &[("story.json", "{}\n")], &["test:S.Works"]);
    t.reviewed("Other", &[("o.txt", "o\n")], &["test:O.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &b);
    assert_eq!(r["cause"], "gate-red", "{}", o.stdout);
    assert!(
        r["reason"]
            .as_str()
            .unwrap()
            .contains("the same tests failed again on the same commit"),
        "{}",
        o.stdout
    );
    assert_eq!(t.events(&b, "gate", "red")[0]["class"], "environment");
}

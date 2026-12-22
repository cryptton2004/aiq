//! A green gate's record belongs to the main it was gated on: once main
//! moves or a later gate of the issue runs, it says nothing more, so the
//! stalled-green watchdog never fires on it.

use crate::common::{self, T};

#[test]
fn a_green_on_a_main_that_moved_is_not_called_stalled() {
    // A gate went green, main moved during it, and the re-gate on the new
    // main was red; the old green record stayed, and two passes later the
    // watchdog called the issue stalled and counted a try (2026-12-18).
    let t = T::tenant("greenmain");
    let go = t.dir.join("go");
    std::fs::write(t.ctl(), format!("waitfile {}\n", go.display())).unwrap();
    let (id, _) = t.reviewed("Story", &[("s.txt", "s\n")], &["test:S.Works"]);
    let c = t.cfg().to_string_lossy().to_string();
    let tick = t
        .aiq_cmd(&t.repo, &["tick", "--config", &c], &[])
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while t.gate_calls().is_empty() {
        assert!(start.elapsed().as_secs() < 20, "the gate never started");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // The owner commits to main while the gate runs; the re-gate is red.
    t.write("owner.txt", "o\n");
    t.git(&["add", "owner.txt"]);
    t.git(&["commit", "-qm", "owner work"]);
    std::fs::write(t.ctl(), "redwith s.txt S.Works\n").unwrap();
    std::fs::write(&go, "").unwrap();
    let o = common::wait(tick);
    assert_eq!(o.code, 0, "{}", o.stdout);
    // Gated again on the new main; then that main itself, which aiq had
    // never gated, and which passes.
    let gates = t.gate_calls();
    assert_eq!(gates.len(), 3, "{gates:?}");
    assert!(gates[2].starts_with(&format!("head={}", t.main_sha())));
    assert_eq!(t.events(&id, "gate", "green").len(), 1);
    for _ in 0..3 {
        t.aiq_cfg(&["tick"]);
    }
    let stalled: Vec<_> = t
        .events(&id, "integrate", "error")
        .into_iter()
        .filter(|e| e["reason"].as_str().unwrap_or("").contains("went green"))
        .collect();
    assert!(stalled.is_empty(), "{stalled:?}");
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let greens: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM kv WHERE key LIKE 'green:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(greens, 0, "no green record is left");
}

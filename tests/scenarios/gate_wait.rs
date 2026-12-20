//! A local gate is told how long aiq waited for memory before it, and its
//! record keeps the wait, so its peaks and waits can be read, not measured.

use crate::common::T;

/// A project asked its gate scripts to wait for free memory and record
/// peaks over several gates (2026-12-15), which aiq's own wait already did
/// without saying so.
#[test]
fn a_gates_log_and_record_say_how_long_it_waited_for_memory() {
    let t = T::tenant("gatewait");
    let (id, _) = t.reviewed("Waited", &[("w.txt", "w\n")], &["test:Read.Works"]);
    let o = t.aiq_cfg(&["tick"]);
    assert!(o.stdout.contains("published"), "{}", o.stdout);
    let ev = t.events(&id, "gate", "green");
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert_eq!(ev[0]["waited_ms"], 0, "{}", ev[0]);
    let log = std::path::PathBuf::from(ev[0]["log"].as_str().unwrap());
    let said = std::fs::read_to_string(log.with_file_name("memory-wait.txt")).unwrap();
    assert!(
        said.starts_with("aiq waited 0 s for memory before this gate"),
        "{said}"
    );
    // The gate's own log is left as the gate wrote it.
    assert!(
        !std::fs::read_to_string(&log)
            .unwrap()
            .contains("aiq waited")
    );
    let s = t.aiq_cfg(&["stats"]);
    assert_eq!(
        s.json["projects"][0]["gates"]["runs"][0]["waited_ms"], 0,
        "{}",
        s.stdout
    );
}

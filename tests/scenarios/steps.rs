//! A slow tick says which of its steps took the time, in run.log.

use crate::common::T;

#[test]
fn a_slow_tick_names_the_steps_that_took_its_time() {
    let t = T::tenant("steps");
    let c = t.cfg().to_string_lossy().to_string();
    // Every half counts as slow here, so even an idle tick is logged.
    let o = t.aiq_env(
        &["run", "--ticks", "1", "--interval", "1", "--config", &c],
        &[("AIQ_SLOW_TICK_MS", "0")],
    );
    assert_eq!(o.code, 0, "{}\n{}", o.stdout, o.stderr);
    let home = t.dir.join("aiqhome");
    let log = std::fs::read_to_string(home.join("logs").join("run.log"))
        .unwrap_or_else(|e| panic!("no run.log under {}: {e}", home.display()));
    let rows: Vec<serde_json::Value> = log
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let integration = rows
        .iter()
        .find(|r| r["half"] == "integration" && r["pass"]["took_ms"].is_object())
        .unwrap_or_else(|| panic!("no timed integration half: {log}"));
    // Time spent waiting on child programs (git, ait) is named too.
    let took = &integration["pass"]["took_ms"];
    assert!(
        took.as_object()
            .is_some_and(|o| o.keys().any(|k| k.starts_with("spawn:"))),
        "{integration}"
    );
    assert!(
        integration["pass"]["ms"].as_i64().is_some(),
        "{integration}"
    );
}

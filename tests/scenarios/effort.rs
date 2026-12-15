//! Workers run at the effort aiq sets for their tier, not at the user's own.

use crate::common::{T, testengine};

/// 2026-12-06: a change in the owner's desktop app moved every Opus worker
/// of a project to `xhigh` effort for a week, because aiq set none and the
/// engine took the user's own; reviews wrote two to five times the output.
/// Now each job runs at `effort.<tier>` (default medium): Claude Code gets
/// it through `CLAUDE_CODE_EFFORT_LEVEL`, and the job records it.
#[test]
fn every_worker_runs_at_its_tiers_effort_and_the_job_records_it() {
    let t = T::tenant("effort");
    // The scripted engine, under Claude Code's name, so aiq treats the
    // command as Claude Code's.
    let bin = t.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join(format!("claude{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(testengine(), &claude).unwrap();
    let ctl = t.dir.join("engine.ctl");
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str(&format!(
        "engine.claude = \"{c}\" \"{l}\" --model {{model}} --session-id {{session}}\n\
         resume.claude = \"{c}\" \"{l}\" --resume {{session}}\n\
         workers = 1\neffort.deep = high\n",
        c = claude.display(),
        l = ctl.display()
    ));
    std::fs::write(t.cfg(), cfg).unwrap();
    std::fs::write(
        &ctl,
        "build write a.txt alpha\nbuild commit\nbuild check test:Read.Works\n\
         verify verdict pass\n",
    )
    .unwrap();
    let a = t.ready("Add a", "a is there");
    // The user's own shell says xhigh: the workers must not inherit it.
    t.tick_until(&[("CLAUDE_CODE_EFFORT_LEVEL", "xhigh")], |_| {
        t.issue(&a)["issue"]["state"] == "done"
    });
    // The build (standard tier) ran at the default, the review (deep) at
    // the tier's own setting.
    let seen = std::fs::read_to_string(t.dir.join("engine.ctl.effort")).unwrap_or_default();
    assert!(seen.contains("kind=build effort=medium"), "{seen}");
    assert!(seen.contains("kind=verify effort=high"), "{seen}");
    assert!(
        !seen.contains("effort=-") && !seen.contains("xhigh"),
        "{seen}"
    );
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let row = |kind: &str| -> serde_json::Value {
        let d: String = db
            .query_row(
                "SELECT data FROM jobs WHERE kind = ?1 ORDER BY id LIMIT 1",
                [kind],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&d).unwrap()
    };
    let (b, v) = (row("build"), row("verify"));
    assert_eq!(
        (&b["effort"], &b["effort_how"]),
        (&"medium".into(), &"env".into()),
        "{b}"
    );
    assert_eq!(
        (&v["effort"], &v["effort_how"]),
        (&"high".into(), &"env".into()),
        "{v}"
    );
    // The started events say it too.
    let n: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM events WHERE kind = 'verify' AND to_state = 'started' \
             AND json_extract(data, '$.effort') = 'high'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
    // A level no engine knows is refused with what to set instead.
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str("effort.standard = huge\n");
    std::fs::write(t.cfg(), cfg).unwrap();
    t.ready("Add b", "b is there");
    let o = t.aiq_cfg(&["tick"]);
    assert_ne!(o.code, 0, "{}", o.stdout);
    assert!(o.stdout.contains("effort.standard = huge"), "{}", o.stdout);
}

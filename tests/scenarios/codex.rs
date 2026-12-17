//! An engine other than Claude: what a Codex review uses is counted.

use crate::common::{T, testengine};

/// 2026-12-16: reviews moved to Codex to spare the Claude plan, and aiq
/// read only Claude's log, so every Codex review counted as no tokens and
/// no money: the cost per landed issue fell for no real reason. A review
/// run by `codex exec --json` now records its tokens (cached input as
/// cache reads), and is priced once the owner sets a price for its model.
#[test]
fn a_codex_review_counts_its_tokens_and_is_priced_by_its_model() {
    let t = T::tenant("codexuse");
    let ctl = t.dir.join("engine.ctl");
    t.with_engine(&format!(
        "workers = 1\ntier.deep = codex:gpt-test\nverify.codex = \"{}\" \"{}\" exec --json --model {{model}}\n",
        testengine().display(),
        ctl.display()
    ));
    std::fs::write(
        &ctl,
        "build write a.txt alpha\nbuild commit\nbuild check test:Read.Works\n\
         verify verdict pass\n",
    )
    .unwrap();
    let a = t.ready("Add a", "a is there");
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let (id, tin, tout, data): (i64, i64, i64, String) = db
        .query_row(
            "SELECT id, tokens_in, tokens_out, data FROM jobs WHERE kind = 'verify'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    let d: serde_json::Value = serde_json::from_str(&data).unwrap();
    // The review ran on Codex with the tier's model.
    let call = t
        .engine_calls()
        .into_iter()
        .find(|c| c.contains("args=exec "))
        .unwrap_or_default();
    assert!(call.contains("--json --model gpt-test"), "{call}");
    assert_eq!(d["model"], "gpt-test", "{d}");
    // Codex's 4,000 input tokens include 3,000 cached ones.
    assert_eq!((tin, tout), (4000, 40), "{d}");
    let u = &d["engine_result"]["usage"];
    assert_eq!(u["input_tokens"], 1000, "{d}");
    assert_eq!(u["cache_read_input_tokens"], 3000, "{d}");
    assert_eq!(d["engine_result"]["session_id"], "t-1", "{d}");
    // Without a price its money is unknown, never zero; with one it is
    // priced like any job: 1,000 x 1 + 40 x 2 + 3,000 x 0.1 per million.
    let root = t.repo.to_string_lossy().to_string();
    assert_eq!(t.aiq(&["project", "add", &root, "--name", "demo"]).code, 0);
    let s = t.serve();
    let job = s.json(&format!("/api/demo/job/{id}"));
    assert!(job["run_cost_usd"].is_null(), "{job}");
    // The numbers say how many jobs have no price, so a total without
    // them is not mistaken for a saving.
    let unpriced = |t: &T| {
        let s = t.aiq_cfg(&["stats", "--since", "1d"]);
        s.json["projects"][0]["unpriced_jobs"]
            .as_i64()
            .unwrap_or(-1)
    };
    let before = unpriced(&t);
    assert!(before >= 1, "{before}");
    assert_eq!(t.aiq(&["price", "gpt-test", "1", "2", "0.1", "1"]).code, 0);
    assert_eq!(unpriced(&t), before - 1);
    let job = s.json(&format!("/api/demo/job/{id}"));
    let money = job["run_cost_usd"].as_f64().unwrap_or(-1.0);
    assert!((money - 0.00138).abs() < 1e-9, "{job}");
}

/// 2026-12-16: a project let Codex pick its own default model
/// (`tier.deep = codex:default`, no `--model`), so every review was
/// recorded as model `default`, and a price set under that word would
/// have kept charging the old rate once Codex moved to another model. aiq
/// now reads the model from Codex's session file and prices the job by
/// it; `default`'s price no longer applies to a job whose model is known.
#[test]
fn a_codex_review_on_its_default_model_is_priced_by_the_model_it_ran() {
    let t = T::tenant("codexdefault");
    let ctl = t.dir.join("engine.ctl");
    t.with_engine(&format!(
        "workers = 1\ntier.deep = codex:default\nverify.codex = \"{}\" \"{}\" exec --json\n",
        testengine().display(),
        ctl.display()
    ));
    std::fs::write(
        &ctl,
        "build write a.txt alpha\nbuild commit\nbuild check test:Read.Works\n\
         verify verdict pass\n",
    )
    .unwrap();
    let a = t.ready("Add a", "a is there");
    t.tick_until(&[], |_| t.issue(&a)["issue"]["state"] == "done");
    let call = t
        .engine_calls()
        .into_iter()
        .find(|c| c.contains("args=exec "))
        .unwrap_or_default();
    assert!(!call.contains("--model"), "{call}");
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let (id, data): (i64, String) = db
        .query_row("SELECT id, data FROM jobs WHERE kind = 'verify'", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    let d: serde_json::Value = serde_json::from_str(&data).unwrap();
    // The tier's word stays the job's model; the engine's result names
    // the model Codex recorded for the session.
    assert_eq!(d["model"], "default", "{d}");
    assert_eq!(d["engine_result"]["model"], "gpt-session", "{d}");
    let root = t.repo.to_string_lossy().to_string();
    assert_eq!(t.aiq(&["project", "add", &root, "--name", "demo"]).code, 0);
    let s = t.serve();
    let unpriced = |t: &T| {
        let s = t.aiq_cfg(&["stats", "--since", "1d"]);
        s.json["projects"][0]["unpriced_jobs"]
            .as_i64()
            .unwrap_or(-1)
    };
    // A price for `default` does not price a job whose model is known.
    assert_eq!(t.aiq(&["price", "default", "9", "9", "9", "9"]).code, 0);
    let before = unpriced(&t);
    assert!(before >= 1, "{before}");
    let job = s.json(&format!("/api/demo/job/{id}"));
    assert!(job["run_cost_usd"].is_null(), "{job}");
    assert_eq!(job["model"], "gpt-session", "{job}");
    // Its own model's price does: 1,000 x 1 + 40 x 2 + 3,000 x 0.1.
    assert_eq!(
        t.aiq(&["price", "gpt-session", "1", "2", "0.1", "1"]).code,
        0
    );
    assert_eq!(unpriced(&t), before - 1);
    let job = s.json(&format!("/api/demo/job/{id}"));
    let money = job["run_cost_usd"].as_f64().unwrap_or(-1.0);
    assert!((money - 0.00138).abs() < 1e-9, "{job}");
}

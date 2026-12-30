//! A setting that names another setting is checked against the rest of
//! the config: refused when the dashboard saves it, and one Needs-you item
//! when the config file holds it, instead of a failed job on every pass.

use crate::common::T;

#[test]
fn a_tier_naming_an_unset_engine_is_refused_on_save() {
    // `tier.deep = opus:medium` (a model and an effort where an engine and
    // a model go) was saved, and every deep job failed for hours
    // (2026-12-19).
    let t = T::tenant("tierfit");
    t.with_engine("");
    let s = t.serve();
    let n = s.json("/api/projects")["projects"][0]["name"]
        .as_str()
        .unwrap()
        .to_string();
    let (code, r) = s.act(
        &n,
        r#"{"do": "set", "key": "tier.deep", "value": "opus:medium"}"#,
    );
    assert_ne!(code, 200, "{r}");
    assert_eq!(r["error"]["code"], "USAGE", "{r}");
    let why = r["error"]["message"].as_str().unwrap_or_default();
    assert!(why.contains("engine.opus is not set"), "{r}");
    assert!(why.contains("effort.deep"), "{r}");
    let (code, r) = s.act(
        &n,
        r#"{"do": "set", "key": "tier.deep", "value": "claude:opus"}"#,
    );
    assert_eq!(code, 200, "{r}");
}

#[test]
fn a_tier_in_the_file_naming_an_unset_engine_is_one_needs_you_item() {
    let t = T::tenant("tierfile");
    t.with_engine("workers = 0\ntier.deep = opus:medium\n");
    let o = t.aiq_cfg(&["run", "--ticks", "1"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(needs.contains("tier.deep = opus:medium"), "{needs}");
    let cfg = std::fs::read_to_string(t.cfg())
        .unwrap()
        .replace("tier.deep = opus:medium", "tier.deep = claude:opus");
    std::fs::write(t.cfg(), cfg).unwrap();
    t.aiq_cfg(&["run", "--ticks", "1"]);
    let needs = t.aiq_cfg(&["status"]).json["needs_you"].to_string();
    assert!(!needs.contains("tier.deep"), "{needs}");
}

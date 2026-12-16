//! Agent tiers as ait knows them (`light`, `standard`, `deep`, and any
//! `tier.<name>` the config adds). An issue's `reviewer` may name an engine
//! (`codex`) or a model instead of a tier; ait refuses those on `ait add
//! --agent` ("unknown agent tier 'codex'", 2026-12-04: three
//! finished builds could not be submitted). aiq passes ait a tier only.

use crate::config::Config;

const BUILT_IN: [&str; 3] = ["light", "standard", "deep"];

fn default_pick(tier: &str) -> &'static str {
    match tier {
        "light" => "claude:haiku",
        "deep" => "claude:opus",
        _ => "claude:sonnet",
    }
}

/// The tier names: the built-in three and the config's `tier.<name>`
/// keys (`tier.frame` is aiq's planner setting, not an ait tier).
fn names(cfg: &Config) -> Vec<String> {
    let mut v: Vec<String> = BUILT_IN.iter().map(|s| s.to_string()).collect();
    for k in cfg.values.keys() {
        if let Some(t) = k.strip_prefix("tier.")
            && t != "frame"
            && t != "triage"
            && !v.iter().any(|x| x == t)
        {
            v.push(t.to_string());
        }
    }
    v
}

/// Whether `name` is a tier (built-in or `tier.<name>`).
pub fn is_tier(cfg: &Config, name: &str) -> bool {
    names(cfg).iter().any(|n| n == name)
}

/// `want` as a tier: itself when it is one; else the tier whose engine,
/// model or `engine:model` it names (`fallback` first when that one
/// matches); else `fallback`.
pub fn tier(cfg: &Config, want: &str, fallback: &str) -> String {
    let want = want.trim();
    if want.is_empty() {
        return fallback.to_string();
    }
    let names = names(cfg);
    if names.iter().any(|n| n == want) {
        return want.to_string();
    }
    let matches = |t: &str| {
        let pick = cfg.get(&format!("tier.{t}"), default_pick(t));
        let (e, m) = pick.split_once(':').unwrap_or((pick.as_str(), ""));
        pick == want || e == want || (!m.is_empty() && m == want)
    };
    if matches(fallback) {
        return fallback.to_string();
    }
    names
        .into_iter()
        .find(|t| matches(t))
        .unwrap_or_else(|| fallback.to_string())
}

/// The tier, engine and model a review asked for on `want` runs on: `want`
/// itself unless its model is the builder's (`built`, engine and model),
/// else the first of deep, standard, light and the config's own tiers
/// whose model is not. `None` when every tier uses the builder's model: an
/// independent review is impossible (two tiers can share one model, so a
/// single re-pick could land on the builder's model again, 2026-12-16).
pub fn independent(
    cfg: &Config,
    want: &str,
    built: &(String, String),
) -> Option<(String, String, String)> {
    let mut order = vec![want.to_string()];
    let fallback = if want == "deep" { "standard" } else { "deep" };
    for t in std::iter::once(fallback.to_string()).chain(names(cfg)) {
        if !order.contains(&t) {
            order.push(t);
        }
    }
    order.into_iter().find_map(|t| {
        let (e, m) = crate::review::pick(cfg, &t);
        ((e.as_str(), m.as_str()) != (built.0.as_str(), built.1.as_str())).then_some((t, e, m))
    })
}

/// The tier of `issue`'s review: its `reviewer` as a tier, else deep
/// (standard when the build was deep).
pub fn review(cfg: &Config, issue: &serde_json::Value) -> String {
    let fallback = if issue["agent"] == "deep" {
        "standard"
    } else {
        "deep"
    };
    tier(cfg, issue["reviewer"].as_str().unwrap_or(""), fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(text: &str) -> Config {
        Config::from_text(text).unwrap()
    }

    #[test]
    fn a_review_never_lands_on_the_builders_model() {
        let built = ("claude".to_string(), "opus".to_string());
        let c = cfg("tier.light = claude:opus\ntier.deep = claude:opus\n");
        // light and deep both use the builder's model: standard is next.
        let (t, _, m) = independent(&c, "light", &built).unwrap();
        assert_eq!((t.as_str(), m.as_str()), ("standard", "sonnet"));
        // Unchanged when the asked tier already differs.
        let (t, _, _) = independent(&cfg(""), "light", &built).unwrap();
        assert_eq!(t, "light");
        // A deep build asking deep goes to standard, as before.
        let (t, _, _) = independent(&cfg(""), "deep", &built).unwrap();
        assert_eq!(t, "standard");
        let all =
            cfg("tier.light = claude:opus\ntier.standard = claude:opus\ntier.deep = claude:opus\n");
        assert!(independent(&all, "light", &built).is_none());
    }

    #[test]
    fn an_engine_name_becomes_the_tier_that_uses_it() {
        let c = cfg("tier.deep = codex:gpt-5\ntier.frame = claude:sonnet");
        assert_eq!(tier(&c, "codex", "standard"), "deep");
        assert_eq!(tier(&c, "gpt-5", "standard"), "deep");
        assert_eq!(tier(&c, "light", "deep"), "light");
        assert_eq!(tier(&c, "", "deep"), "deep");
        // No tier uses it: the default reviewer tier, never the raw name.
        assert_eq!(tier(&cfg(""), "codex", "deep"), "deep");
        assert_eq!(tier(&cfg(""), "frame", "deep"), "deep");
        assert_eq!(tier(&cfg(""), "opus", "standard"), "deep");
        // WEB-105-17's reviewer was `codex`: ait is never handed it.
        let issue = serde_json::json!({"reviewer": "codex", "agent": "deep"});
        assert_eq!(review(&cfg(""), &issue), "standard");
        assert_eq!(review(&c, &issue), "deep");
    }
}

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

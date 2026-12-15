//! The effort level every worker runs at (`effort.<tier>`, default
//! `medium`). aiq states it on each launch instead of leaving it to the
//! engine, because an engine left alone takes the effort from its user's
//! own settings: every Opus worker of one project ran at `xhigh` for a week
//! after a change in its owner's desktop app (2026-12-06), and its reviews
//! wrote two to five times the output.
//!
//! How the level reaches the engine, first that applies:
//! - **command:** the command names `{effort}`, and aiq fills it in.
//! - **env:** the command runs Claude Code, and aiq sets
//!   `CLAUDE_CODE_EFFORT_LEVEL`, which overrides the effort of the session.
//! - **arg:** the command is `codex exec …`, and aiq adds
//!   `-c model_reasoning_effort=<level>` after `exec` (`max` is `xhigh`
//!   there, Codex's highest).
//! - **unset:** any other engine: aiq cannot set it, and says so.
//!
//! `effort.<tier> = engine` sets nothing on purpose (`how` = `engine`).
//! Every job records `effort` and `effort_how` in its data.

use crate::config::Config;
use crate::error::{AiqError, Result};
use serde_json::{Value, json};

/// The levels a tier may name, besides `engine`.
pub const LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// What aiq does when a tier names no effort.
pub const DEFAULT: &str = "medium";

/// The environment variable Claude Code reads its effort from.
pub const CLAUDE_ENV: &str = "CLAUDE_CODE_EFFORT_LEVEL";

/// The effort a job runs at, and how aiq passed it on.
#[derive(Debug, Clone, PartialEq)]
pub struct Effort {
    /// The tier whose `effort.<tier>` it is.
    pub tier: String,
    /// The level (`medium`), or `engine` when aiq leaves it to the engine.
    pub level: String,
    /// The value the engine was given (Codex has no `max`: `xhigh`).
    pub sent: Option<String>,
    /// `command`, `env`, `arg`, `unset` or `engine` (module docs).
    pub how: &'static str,
    /// The variable to set in the job's environment, if any.
    pub env: Option<(String, String)>,
}

impl Effort {
    /// Adds the effort to a job's data: `effort`, `effort_how`, and the
    /// variable (if any) to its `env` list.
    pub fn stamp(&self, data: &mut Value) {
        data["effort"] = json!(self.level);
        data["effort_how"] = json!(self.how);
        data["effort_tier"] = json!(self.tier);
        data["effort_sent"] = json!(self.sent);
        if let Some((k, v)) = &self.env
            && let Some(list) = data["env"].as_array_mut()
        {
            list.push(json!([k, v]));
        }
    }
}

/// The level `effort.<tier>` names (default `medium`), checked.
pub fn level(cfg: &Config, tier: &str) -> Result<String> {
    let key = format!("effort.{tier}");
    let v = cfg.get(&key, DEFAULT).trim().to_lowercase();
    if v == "engine" || LEVELS.contains(&v.as_str()) {
        return Ok(v);
    }
    Err(AiqError::config(format!(
        "{key} = {v}: the effort must be one of {} or engine",
        LEVELS.join(", ")
    ))
    .next(format!("set {key} = medium in tools/aiq/default.cfg")))
}

/// Whether `word` (the command's first word) starts `name` (`claude`,
/// `C:\tools\claude.exe`).
fn runs(word: &str, name: &str) -> bool {
    let file = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let stem = file
        .strip_suffix(".exe")
        .or_else(|| file.strip_suffix(".cmd"))
        .unwrap_or(file);
    stem.eq_ignore_ascii_case(name)
}

/// Applies `effort.<tier>` to a job's command words (already split, with
/// `{model}`, the tools and the rest filled in). Returns what it did.
pub fn apply(cfg: &Config, tier: &str, words: &mut Vec<String>) -> Result<Effort> {
    let level = level(cfg, tier)?;
    let named = words.iter().any(|w| w.contains("{effort}"));
    let first = words.first().cloned().unwrap_or_default();
    let claude = runs(&first, "claude");
    let made = |how: &'static str, sent: Option<String>, env: bool| Effort {
        tier: tier.to_string(),
        level: level.clone(),
        how,
        env: (env && claude).then(|| (CLAUDE_ENV.to_string(), level.clone())),
        sent,
    };
    if level == "engine" {
        if named {
            return Err(AiqError::config(format!(
                "effort.{tier} = engine, but the command passes {{effort}}"
            ))
            .next(format!(
                "set effort.{tier} to a level, or take {{effort}} out of the command"
            )));
        }
        return Ok(made("engine", None, false));
    }
    if named {
        for w in words.iter_mut() {
            *w = w.replace("{effort}", &level);
        }
        // Claude Code's variable wins over its flag: an inherited one
        // would undo the flag, so it is set to the same level.
        return Ok(made("command", Some(level.clone()), true));
    }
    if claude {
        return Ok(made("env", Some(level.clone()), true));
    }
    if runs(&first, "codex") && words.get(1).is_some_and(|w| w == "exec") {
        let codex = if level == "max" {
            "xhigh"
        } else {
            level.as_str()
        };
        let setting = format!("model_reasoning_effort={codex}");
        // An override already in the command (the project's own, or one
        // from tools.<kind>) would win over a second one: it is replaced.
        let mut replaced = false;
        for w in words.iter_mut() {
            if let Some(at) = w.find("model_reasoning_effort=") {
                *w = format!("{}{setting}", &w[..at]);
                replaced = true;
            }
        }
        if !replaced {
            if words.get(2).is_some_and(|w| w == "resume") {
                // Not guessed at: where a resume takes options varies.
                return Ok(made("unset", None, false));
            }
            words.splice(2..2, ["-c".to_string(), setting]);
        }
        return Ok(made("arg", Some(codex.to_string()), false));
    }
    Ok(made("unset", None, false))
}

/// Tiers whose engine command gets no effort from aiq (`how` = `unset`),
/// as `effort.<tier>: <why>` lines for `aiq status` and the Settings page.
pub fn unset(cfg: &Config) -> Vec<String> {
    let mut tiers: Vec<String> = ["light", "standard", "deep", "frame", "triage"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    for k in cfg.values.keys() {
        if let Some(t) = k.strip_prefix("tier.")
            && !tiers.iter().any(|x| x == t)
        {
            tiers.push(t.to_string());
        }
    }
    let mut out = Vec::new();
    for t in tiers {
        let pick = cfg.get(&format!("tier.{t}"), "");
        let Some((engine, _)) = pick.split_once(':') else {
            continue;
        };
        let Some(cmd) = cfg.values.get(&format!("engine.{engine}")) else {
            continue;
        };
        let mut words: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
        if let Ok(e) = apply(cfg, &t, &mut words)
            && e.how == "unset"
        {
            out.push(format!(
                "effort.{t}: tier {t} runs engine {engine}, whose command has no {{effort}}, so its effort comes from that engine's own settings"
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(text: &str) -> Config {
        Config::from_text(text).unwrap()
    }

    fn words(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn claude_gets_the_tier_effort_through_its_environment() {
        let mut w = words("claude -p --model opus");
        let e = apply(&cfg(""), "deep", &mut w).unwrap();
        assert_eq!(e.level, "medium");
        assert_eq!(e.how, "env");
        assert_eq!(
            e.env,
            Some(("CLAUDE_CODE_EFFORT_LEVEL".into(), "medium".into()))
        );
        assert_eq!(w, words("claude -p --model opus"));
        let mut w = words(r"C:\bin\claude.exe -p");
        let e = apply(&cfg("effort.light = low"), "light", &mut w).unwrap();
        assert_eq!((e.level.as_str(), e.how), ("low", "env"));
    }

    #[test]
    fn a_command_that_names_the_effort_wins() {
        let mut w = words("claude -p --effort {effort}");
        let e = apply(&cfg("effort.deep = high"), "deep", &mut w).unwrap();
        assert_eq!(e.how, "command");
        assert_eq!(e.env, Some((CLAUDE_ENV.into(), "high".into())));
        assert_eq!(w, words("claude -p --effort high"));
        let mut w = words("my-wrapper --level {effort}");
        let e = apply(&cfg(""), "deep", &mut w).unwrap();
        assert_eq!((e.how, e.env), ("command", None));
        assert_eq!(w, words("my-wrapper --level medium"));
    }

    #[test]
    fn codex_gets_it_as_a_config_override_after_exec() {
        let mut w = words("codex exec --json -m gpt -");
        let e = apply(&cfg("effort.deep = max"), "deep", &mut w).unwrap();
        assert_eq!((e.level.as_str(), e.how), ("max", "arg"));
        assert_eq!(
            w,
            words("codex exec -c model_reasoning_effort=xhigh --json -m gpt -")
        );
        assert_eq!(e.sent.as_deref(), Some("xhigh"));
        // An override already there is replaced, never doubled.
        let mut w = words("codex exec -c model_reasoning_effort=high --json -");
        apply(&cfg(""), "deep", &mut w).unwrap();
        assert_eq!(
            w,
            words("codex exec -c model_reasoning_effort=medium --json -")
        );
        let mut w = words("codex exec resume --last");
        assert_eq!(apply(&cfg(""), "deep", &mut w).unwrap().how, "unset");
    }

    #[test]
    fn other_engines_and_engine_level_set_nothing() {
        let mut w = words("myagent run");
        let e = apply(&cfg(""), "standard", &mut w).unwrap();
        assert_eq!((e.how, e.env.clone()), ("unset", None));
        assert_eq!(w, words("myagent run"));
        let mut w = words("claude -p");
        let e = apply(&cfg("effort.standard = engine"), "standard", &mut w).unwrap();
        assert_eq!((e.level.as_str(), e.how, e.env), ("engine", "engine", None));
        // codex without exec is not guessed at.
        let mut w = words("codex --json");
        assert_eq!(apply(&cfg(""), "deep", &mut w).unwrap().how, "unset");
    }

    #[test]
    fn a_bad_level_is_a_config_error() {
        // Refused when the config is read, and again at a launch.
        assert!(Config::from_text("effort.deep = huge").is_err());
        let mut bad = cfg("");
        bad.values.insert("effort.deep".into(), "huge".into());
        let mut w = words("claude -p");
        assert!(apply(&bad, "deep", &mut w).is_err());
        let mut w = words("claude -p --effort {effort}");
        assert!(apply(&cfg("effort.deep = engine"), "deep", &mut w).is_err());
    }

    #[test]
    fn stamp_records_the_effort_and_adds_the_variable() {
        let mut d = json!({"env": [["A", "1"]]});
        let mut w = words("claude -p");
        apply(&cfg(""), "deep", &mut w).unwrap().stamp(&mut d);
        assert_eq!(d["effort"], "medium");
        assert_eq!(d["effort_how"], "env");
        assert_eq!(d["env"][1], json!(["CLAUDE_CODE_EFFORT_LEVEL", "medium"]));
        assert_eq!(
            (&d["effort_tier"], &d["effort_sent"]),
            (&json!("deep"), &json!("medium"))
        );
    }

    #[test]
    fn unset_names_tiers_whose_engine_cannot_take_an_effort() {
        let c = cfg("tier.deep = other:x\nengine.other = other run\nengine.claude = claude -p");
        let u = unset(&c);
        assert_eq!(u.len(), 1);
        assert!(u[0].starts_with("effort.deep:"));
    }
}

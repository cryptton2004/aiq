//! The delegation pilot (`lead_trial`): eligible builds are split at random,
//! per issue, into a `lead` arm that is offered the subagent tool and a
//! `control` arm that is not. The arm is kept per issue at its first build
//! and every later build of the issue inherits it, whatever the config says
//! by then. A build recovering from a cut-off subagent gets no subagent tool
//! and keeps its arm, so the arm's failures stay in its numbers.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use serde_json::{Value, json};

/// Changing it reshuffles the arms of issues not yet enrolled.
const SALT: &str = "aiq-lead-trial-1";
const KEY: &str = "lead_arm:";
const TOOLS: [&str; 2] = ["Agent", "Task"];

/// An issue's place in the pilot, fixed at its first build.
#[derive(Debug, Clone, PartialEq)]
pub struct Enrolment {
    pub arm: String,
    pub reason: String,
    pub at: i64,
    pub phase: String,
}

impl Enrolment {
    pub fn lead(&self) -> bool {
        self.arm == "lead"
    }
}

/// `pilot` or `on` while the trial enrols issues; `None` when off.
pub fn phase(cfg: &Config) -> Option<String> {
    let p = cfg.get("lead_trial", "off").trim().to_ascii_lowercase();
    matches!(p.as_str(), "pilot" | "on").then_some(p)
}

/// FNV-1a over the salt, the project and the issue id: stable across
/// releases and machines, and independent of the other trials' splits.
fn hash(project: &str, id: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in format!("{SALT}|{project}|{id}").bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    // FNV's high bits barely move between ids that differ in one digit;
    // a 64-bit finaliser spreads every input bit over the result.
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

/// The arm an issue would be given.
pub fn split(project: &str, id: &str) -> &'static str {
    if (hash(project, id) >> 32) & 1 == 0 {
        "lead"
    } else {
        "control"
    }
}

/// Why `show`'s issue is eligible under `lead_when`, or `None`.
pub fn eligible(cfg: &Config, show: &Value) -> Result<Option<String>> {
    let rule = cfg.get("lead_when", "deep");
    let rule = rule.trim();
    let issue = &show["issue"];
    if rule == "deep" {
        return Ok((issue["agent"] == "deep").then(|| "deep tier".to_string()));
    }
    if let Some(label) = rule.strip_prefix("label:").map(str::trim)
        && !label.is_empty()
    {
        let has = issue["labels"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x == label));
        return Ok(has.then(|| format!("label {label}")));
    }
    Err(
        AiqError::config(format!("lead_when = {rule}: use deep or label:<name>"))
            .next("set lead_when = deep (or label:<name>) in the project's config"),
    )
}

/// The issue's enrolment: the kept one, else a new one when the trial is
/// on and the issue is eligible (kept and logged as an event).
pub fn enrolment(repo: &Repo, cfg: &Config, id: &str, show: &Value) -> Result<Option<Enrolment>> {
    let c = db::open()?;
    let key = format!("{KEY}{id}");
    if let Some(kept) =
        db::kv_get(&c, &repo.project, &key)?.and_then(|v| serde_json::from_str::<Value>(&v).ok())
    {
        return Ok(Some(Enrolment {
            arm: kept["arm"].as_str().unwrap_or("control").to_string(),
            reason: kept["reason"].as_str().unwrap_or("").to_string(),
            at: kept["at"].as_i64().unwrap_or(0),
            phase: kept["phase"].as_str().unwrap_or("").to_string(),
        }));
    }
    let Some(phase) = phase(cfg) else {
        return Ok(None);
    };
    let Some(reason) = eligible(cfg, show)? else {
        return Ok(None);
    };
    let e = Enrolment {
        arm: split(&repo.project, id).to_string(),
        reason,
        at: now_i64(),
        phase,
    };
    let v = json!({"arm": e.arm, "reason": e.reason, "at": e.at, "phase": e.phase});
    db::kv_set(&c, &repo.project, &key, &v.to_string())?;
    events::append(repo, Some(id), "lead", "enrolled", v)?;
    Ok(Some(e))
}

/// Before a build's claim: refuses a setup in which the arms would not
/// differ, then enrols the issue (or returns its kept enrolment).
pub fn before_claim(
    repo: &Repo,
    cfg: &Config,
    id: &str,
    show: &Value,
    line: &str,
) -> Result<Option<Enrolment>> {
    let c = db::open()?;
    let kept = db::kv_get(&c, &repo.project, &format!("{KEY}{id}"))?.is_some();
    check(cfg, kept, line)?;
    enrolment(repo, cfg, id, show)
}

/// What an enrolled build runs with: its command line (the subagent tool
/// offered in the lead arm unless it is recovering from a cut-off), the
/// brief's lead section, and the job's `lead` record.
pub struct Build {
    pub line: String,
    pub section: String,
    pub data: Value,
}

pub fn for_build(
    repo: &Repo,
    cfg: &Config,
    e: Option<&Enrolment>,
    why: Option<&str>,
    line: String,
) -> Result<Build> {
    let Some(e) = e else {
        return Ok(Build {
            line,
            section: String::new(),
            data: Value::Null,
        });
    };
    let back = recovering(why);
    let (line, offered) = if e.lead() && !back {
        offer(&line)
    } else {
        (line, false)
    };
    let section = if offered {
        section(repo, cfg)?
    } else {
        String::new()
    };
    let data = json!({"arm": e.arm, "reason": e.reason, "phase": e.phase, "enrolled_at": e.at,
        "offered": offered, "recovering": back,
        "max_delegations": cfg.num("lead_max_delegations")?});
    Ok(Build {
        line,
        section,
        data,
    })
}

/// Every issue enrolled in the project: `(issue, enrolment)`.
pub fn enrolled(project: &str) -> Result<Vec<(String, Value)>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT key, value FROM kv WHERE project = ?1 AND key LIKE 'lead_arm:%' ORDER BY key",
        )
        .db()?;
    let rows = st
        .query_map([project], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .db()?
        .filter_map(|r| r.ok())
        .filter_map(|(k, v)| {
            let id = k.strip_prefix(KEY)?.to_string();
            Some((id, serde_json::from_str(&v).ok()?))
        })
        .collect();
    Ok(rows)
}

/// The owner's actions per issue: `(at, data)` of every `owner` event.
pub fn owner_events(
    project: &str,
) -> Result<std::collections::BTreeMap<String, Vec<(i64, Value)>>> {
    let c = db::open()?;
    let mut st = c
        .prepare("SELECT at_ms, issue, data FROM events WHERE project = ?1 AND kind = 'owner' AND issue IS NOT NULL")
        .db()?;
    let mut m: std::collections::BTreeMap<String, Vec<(i64, Value)>> = Default::default();
    let rows = st
        .query_map([project], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .db()?;
    for (at, issue, d) in rows.filter_map(|r| r.ok()) {
        let d = d
            .and_then(|d| serde_json::from_str(&d).ok())
            .unwrap_or(Value::Null);
        m.entry(issue).or_default().push((at, d));
    }
    Ok(m)
}

fn is_claude(line: &str) -> bool {
    let words = crate::lean::words(line);
    let prog = words.first().map(String::as_str).unwrap_or("");
    let name = prog
        .trim_matches('"')
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    name == "claude" || name.starts_with("claude.")
}

/// Refuses, before a claim, a setup in which the arms would not differ:
/// workers that keep subagents anyway, or a command that forbids them.
pub fn check(cfg: &Config, enrolled: bool, line: &str) -> Result<()> {
    if !enrolled && phase(cfg).is_none() {
        return Ok(());
    }
    if crate::lean::subagents_on(cfg) {
        return Err(AiqError::config(
            "lead_trial needs subagents = off: with it on, the control arm can delegate too",
        )
        .next("set subagents = off, or lead_trial = off"));
    }
    if !is_claude(line) {
        return Ok(());
    }
    let words = crate::lean::words(line);
    let forbids = words.windows(2).any(|w| {
        matches!(w[0].as_str(), "--disallowedTools" | "--disallowed-tools")
            && w[1].split(',').any(|t| TOOLS.contains(&t.trim()))
    }) || words.iter().any(|w| {
        ["--disallowedTools=", "--disallowed-tools="]
            .iter()
            .any(|p| {
                w.strip_prefix(p)
                    .is_some_and(|l| l.split(',').any(|t| TOOLS.contains(&t.trim())))
            })
    });
    if forbids {
        return Err(AiqError::config(
            "lead_trial: the build command forbids the subagent tool, so the lead arm cannot delegate",
        )
        .next("take Agent and Task out of --disallowedTools in engine.* or tools.build, or set lead_trial = off"));
    }
    Ok(())
}

/// `line` with `Agent` added to its tool lists (`--tools` and any
/// `--allowedTools`), for a lead-arm build on a claude engine. Whether it
/// was offered comes back too: other engines run as written.
pub fn offer(line: &str) -> (String, bool) {
    if !is_claude(line) {
        return (line.to_string(), false);
    }
    let mut words = crate::lean::words(line);
    let lists = ["--tools", "--allowedTools", "--allowed-tools"];
    let add = |list: &str| -> String {
        let has = list
            .split(',')
            .any(|t| matches!(t.trim(), "Agent" | "Task" | "default"));
        if has || list.is_empty() {
            list.to_string()
        } else {
            format!("{list},Agent")
        }
    };
    for i in 0..words.len() {
        let w = words[i].clone();
        if let Some((flag, list)) = w.split_once('=')
            && lists.contains(&flag)
        {
            words[i] = format!("{flag}={}", add(list));
        } else if i > 0 && lists.contains(&words[i - 1].as_str()) && !w.starts_with('-') {
            words[i] = add(&w);
        }
    }
    (words.join(" "), true)
}

/// Whether a build resumes after its subagent was cut off: it then
/// finishes the work itself, and gets no subagent tool.
pub fn recovering(why: Option<&str>) -> bool {
    why.is_some_and(|w| w.contains(crate::worker::SUBAGENT_CUT.trim()))
}

const DEFAULT: &str = "## Delegating\n\n\
You own this build: the plan, the integration, the final evidence and the submit. You may hand \
up to {max} bounded pieces of work to subagents (the Agent tool) when a piece is separable and \
would fill your context with reading you do not need to keep. Do small or tightly coupled work \
yourself.\n\n\
- Give each subagent a full handoff: the criteria it serves, the files or contract it may \
change, the existing check that proves it, the decisions made so far and the project's rules.\n\
- Ask for a short report: what changed, which files, which check ran and its result, and what \
it could not do.\n\
- Run subagents one at a time and wait for each to finish before you go on.\n\
- Treat a report as a claim: read the combined diff yourself and run the final checks yourself.\n\
- When a piece fails, fix it yourself or stop; the issue's criteria are the whole scope.\n";

/// The lead section of a lead-arm brief: `prompt.lead` when set, else
/// aiq's own text, with `{max}` as `lead_max_delegations`.
pub fn section(repo: &Repo, cfg: &Config) -> Result<String> {
    let max = cfg.num("lead_max_delegations")?.to_string();
    let text = match cfg.values.get("prompt.lead") {
        Some(file) => std::fs::read_to_string(repo.root.join(file))
            .map_err(|e| AiqError::config(format!("prompt.lead {file}: {e}")))?,
        None => DEFAULT.to_string(),
    };
    Ok(format!("\n{}\n", text.trim_end().replace("{max}", &max)))
}

/// Keeps a claude job's [`facts`] in its `engine_result` as `run`.
pub fn stamp(result: &mut Value, log: &str) {
    if result.is_object() && result["engine"] != "codex" {
        result["run"] = facts(log);
    }
}

/// A run's shape from its stream-json log, kept at the job's end:
/// subagents started, the models they ran, the largest main request and
/// the engine's version.
pub fn facts(text: &str) -> Value {
    let mut started = std::collections::BTreeSet::new();
    let mut models = std::collections::BTreeSet::new();
    let mut peak: i64 = 0;
    let mut version = Value::Null;
    for v in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
    {
        if v["type"] == "system" && v["subtype"] == "init" && v["claude_code_version"].is_string() {
            version = v["claude_code_version"].clone();
        }
        if v["type"] != "assistant" {
            continue;
        }
        let m = &v["message"];
        if v["parent_tool_use_id"].is_string() {
            if let Some(model) = m["model"].as_str() {
                models.insert(model.to_string());
            }
            continue;
        }
        let u = &m["usage"];
        let n = |k: &str| u[k].as_i64().unwrap_or(0);
        peak = peak.max(
            n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens"),
        );
        for c in m["content"].as_array().into_iter().flatten() {
            if c["type"] == "tool_use"
                && TOOLS.iter().any(|t| c["name"] == *t)
                && let Some(id) = c["id"].as_str()
            {
                started.insert(id.to_string());
            }
        }
    }
    json!({"delegations": started.len(), "child_models": models.into_iter().collect::<Vec<_>>(),
        "peak_context": peak, "engine_version": version})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(pairs: &[(&str, &str)]) -> Config {
        Config {
            file: None,
            values: pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            file_values: Default::default(),
            dashboard: Default::default(),
            main_branch: "main".into(),
            worktrees: String::new(),
        }
    }

    #[test]
    fn the_split_is_stable_balanced_and_not_the_other_trials() {
        let ids: Vec<String> = (1..=400).map(|n| format!("APP-1-{n:02}")).collect();
        let lead = ids.iter().filter(|i| split("demo", i) == "lead").count();
        assert!((160..=240).contains(&lead), "{lead} of 400 in the lead arm");
        assert_eq!(split("demo", "APP-1-07"), split("demo", "APP-1-07"));
        // Not the prohibition trial's split (byte sum parity) in disguise.
        let same = ids
            .iter()
            .filter(|i| {
                let even = i.bytes().map(u32::from).sum::<u32>() % 2 == 0;
                even == (split("demo", i) == "lead")
            })
            .count();
        assert!((140..=260).contains(&same), "{same}");
    }

    #[test]
    fn eligibility_follows_lead_when() {
        let deep = json!({"issue": {"agent": "deep", "labels": ["big"]}});
        let std = json!({"issue": {"agent": "standard", "labels": []}});
        assert_eq!(
            eligible(&cfg(&[]), &deep).unwrap().as_deref(),
            Some("deep tier")
        );
        assert_eq!(eligible(&cfg(&[]), &std).unwrap(), None);
        let by = cfg(&[("lead_when", "label:big")]);
        assert_eq!(eligible(&by, &deep).unwrap().as_deref(), Some("label big"));
        assert_eq!(eligible(&by, &std).unwrap(), None);
        assert!(eligible(&cfg(&[("lead_when", "huge")]), &deep).is_err());
        assert_eq!(phase(&cfg(&[])), None);
        assert_eq!(
            phase(&cfg(&[("lead_trial", "pilot")])).as_deref(),
            Some("pilot")
        );
    }

    #[test]
    fn only_a_claude_command_is_offered_the_subagent_tool() {
        let (l, ok) =
            offer("claude -p --tools Read,Bash --allowedTools Bash,Read --strict-mcp-config");
        assert!(ok);
        assert_eq!(
            l,
            "claude -p --tools Read,Bash,Agent --allowedTools Bash,Read,Agent --strict-mcp-config"
        );
        let (l, _) = offer("claude -p --tools=Read,Agent");
        assert_eq!(l, "claude -p --tools=Read,Agent");
        assert_eq!(
            offer("codex exec --json"),
            ("codex exec --json".to_string(), false)
        );
        let on = cfg(&[("lead_trial", "on"), ("subagents", "on")]);
        assert!(check(&on, false, "claude -p").is_err());
        let off = cfg(&[("lead_trial", "on")]);
        assert!(check(&off, false, "claude -p --disallowedTools Agent").is_err());
        assert!(check(&off, false, "claude -p --disallowedTools WebFetch").is_ok());
        assert!(check(&cfg(&[]), false, "claude -p --disallowedTools Agent").is_ok());
        assert!(recovering(Some("subagent cut off: the engine exited")));
        assert!(!recovering(Some("no progress")));
    }

    #[test]
    fn a_runs_shape_counts_subagents_their_models_and_the_peak() {
        let lines = [
            r#"{"type":"system","subtype":"init","claude_code_version":"9.9.9"}"#,
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"usage":{"input_tokens":10,"cache_read_input_tokens":90000},"content":[{"type":"tool_use","id":"t1","name":"Agent"}]}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"t1","message":{"model":"claude-haiku","usage":{"input_tokens":999999}}}"#,
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"usage":{"input_tokens":5,"cache_read_input_tokens":40000},"content":[{"type":"tool_use","id":"t1","name":"Agent"},{"type":"tool_use","id":"t2","name":"Read"}]}}"#,
        ];
        let f = facts(&lines.join("\n"));
        assert_eq!(f["delegations"], 1);
        assert_eq!(f["child_models"], json!(["claude-haiku"]));
        assert_eq!(f["peak_context"], 90010);
        assert_eq!(f["engine_version"], "9.9.9");
    }
}

//! A triage worker's brief, its one proposal, the checks aiq makes on it
//! and how it is applied (see [`crate::triage`]); and the owner's overrule.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events;
use crate::regate::OWNER;
use crate::triage::{MARK, actions, claim, key, tip};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::path::Path;

/// The project's `decisions` file as main has it (a checkout or a branch
/// cannot change the rules triage applies), at most 200 lines.
pub fn decisions(repo: &Repo, cfg: &Config) -> Result<Option<String>> {
    let Some(file) = cfg.values.get("decisions") else {
        return Ok(None);
    };
    let spec = format!("{}:{file}", repo.main_ref(cfg));
    let text = crate::git::ok(&repo.root, &["show", &spec])
        .map_err(|e| AiqError::config(format!("decisions {file} on main: {}", e.message)))?;
    Ok(Some(text.lines().take(200).collect::<Vec<_>>().join("\n")))
}

/// The triage brief: the stop, the issue, the rules, the allowed actions.
pub fn brief(show: &Value, stop: &str, cause: &str, rules: Option<&str>, out: &Path) -> String {
    let issue = &show["issue"];
    let id = issue["id"].as_str().unwrap_or("");
    let mut t = format!(
        "# Triage {id}: {}\n\nThis issue stopped and would wait on the owner. Decide whether one \
         of the actions below settles it without them. Read what you need; change nothing.\n\n\
         ## The stop\n\n{}\n\n## Outcome\n\n{}\n",
        issue["title"].as_str().unwrap_or(""),
        stop.trim().trim_end_matches("wake: owner").trim_end(),
        issue["body"].as_str().unwrap_or("").trim()
    );
    for c in show["criteria"].as_array().into_iter().flatten() {
        t.push_str(&format!("- {}\n", c["text"].as_str().unwrap_or("")));
    }
    let notes: Vec<&str> = show["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["body"].as_str())
        .collect();
    if !notes.is_empty() {
        let from = notes.len().saturating_sub(10);
        t.push_str(&format!(
            "\n## The issue's newest notes\n\n{}\n",
            notes[from..]
                .iter()
                .map(|n| format!("- {n}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    match rules {
        Some(r) if !r.trim().is_empty() => t.push_str(&format!(
            "\n## The owner's decisions file\n\nOnly these settle a question for the owner:\n\n{}\n",
            r.trim_end()
        )),
        _ => t.push_str("\n## The owner's decisions file\n\nNone: `decided` is not open to you.\n"),
    }
    let allowed = actions(cause);
    let what = |a: &str| match a {
        "retry" => "start the work again as it is (the stop was not the work's fault)",
        "review-again" => "review it again (the review stopped for a reason outside the change)",
        "regate" => "gate the same commit again (the red was the gate's fault, not the change's)",
        "split" => "propose parts to split it into (`split: <title>; <title>`); the owner decides",
        "decided" => {
            "a line of the decisions file settles it: give `rule: <that line>` and `answer: <the ruling for the builder>`"
        }
        _ => "only the owner can decide: a product or scope choice, or nothing above fits",
    };
    t.push_str("\n## What you may propose\n\n");
    for a in allowed {
        t.push_str(&format!("- `{a}`: {}\n", what(a)));
    }
    t.push_str(crate::proofkinds::RULES);
    t.push_str(&format!(
        "\nNever propose to change protected paths, approvals, spend, the breaker or anything the \
         owner stopped. When in doubt, `owner`.\n\n## How to finish\n\nWrite to `{}`: one line \
         `action: <one of the above>`, one line `why: <one sentence>`, and the lines that action \
         needs. Then stop.\n",
        out.display()
    ));
    t
}

/// A triage worker's proposal.
#[derive(Debug, Default, PartialEq)]
pub struct Proposal {
    pub action: String,
    pub why: String,
    pub rule: String,
    pub answer: String,
    pub split: Vec<String>,
}

pub fn parse(text: &str) -> Proposal {
    let mut p = Proposal::default();
    for l in text.lines() {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let v = v.trim().to_string();
        match k.trim().to_lowercase().as_str() {
            "action" if p.action.is_empty() => p.action = v.to_lowercase(),
            "why" if p.why.is_empty() => p.why = v,
            "rule" if p.rule.is_empty() => p.rule = v.trim_matches('"').to_string(),
            "answer" if p.answer.is_empty() => p.answer = v,
            "split" if p.split.is_empty() => {
                p.split = v
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            _ => {}
        }
    }
    p
}

fn plain(s: &str) -> String {
    s.trim()
        .trim_start_matches(['-', '*'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Whether the proposal may be applied to this stop: an allowed action,
/// a reason, and for `decided` an answer and a rule that is (part of) a
/// line of the decisions file.
pub fn check(p: &Proposal, cause: &str, rules: Option<&str>) -> std::result::Result<(), String> {
    if !actions(cause).contains(&p.action.as_str()) {
        return Err(format!(
            "it proposed `{}`, which is not allowed for this stop",
            p.action
        ));
    }
    if p.why.is_empty() {
        return Err("it gave no reason".to_string());
    }
    match p.action.as_str() {
        "decided" => {
            let rule = plain(&p.rule);
            if p.answer.is_empty() || rule.len() < 8 {
                return Err("its decision named no answer or no rule".to_string());
            }
            if !rules
                .into_iter()
                .flat_map(str::lines)
                .any(|l| plain(l).contains(&rule))
            {
                return Err(format!(
                    "its rule \"{}\" is not in the decisions file on main",
                    p.rule
                ));
            }
        }
        "split" if p.split.is_empty() => return Err("its split named no part".to_string()),
        _ => {}
    }
    Ok(())
}

/// Applies a finished triage job's proposal, once, if the issue is still
/// as the job saw it.
pub fn apply(
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    job: i64,
    d: &Value,
    p: &Proposal,
) -> Result<Value> {
    let stop = d["stop"].as_str().unwrap_or("");
    let cause = d["cause"].as_str().unwrap_or("");
    let row = |state: &str, why: &str| json!({"issue": id, "kind": "triage", "job": job, "state": state, "action": p.action, "reason": why});
    let show = ait.fresh(&["show", id])?;
    let now_stop = show["issue"]["reason"].as_str().unwrap_or("");
    // A stop triage may no longer take (a job started before the rules
    // changed) stays with the owner.
    if show["issue"]["state"] != "blocked"
        || now_stop != stop
        || crate::triage::cause(now_stop).is_none()
        || claim(&show) != d["claim"].as_str().unwrap_or("")
        || tip(repo, cfg, id)? != d["tip"].as_str().unwrap_or("")
    {
        events::append(repo, Some(id), "triage", "stale", json!({"job": job}))?;
        return Ok(row(
            "stale",
            "the issue changed while triage ran: nothing applied",
        ));
    }
    // From here its ruling is written: an error parks the issue at once.
    crate::isolate::writing(job)?;
    let c = db::open()?;
    db::kv_set(&c, &repo.project, &key(id), stop)?;
    let rules = decisions(repo, cfg)?;
    let to_owner = |why: &str, data: Value| -> Result<Value> {
        let mut data = data;
        data["job"] = json!(job);
        data["why"] = json!(why);
        data["stop"] = json!(stop);
        events::append(repo, Some(id), "triage", "owner", data)?;
        Ok(row("owner", why))
    };
    if let Err(w) = check(p, cause, rules.as_deref()) {
        return to_owner(
            &format!("triage proposed nothing aiq may apply: {w}"),
            json!({}),
        );
    }
    let advice = format!("{} {}", p.answer, p.why);
    if let Some(w) = crate::proofkinds::advice_refused(&advice, &crate::listkeys::held(repo, id)?) {
        return to_owner(
            &format!("triage advised proof the gate refuses: {w}"),
            json!({}),
        );
    }
    let session = format!("{}triage-{id}", cfg.get("session_prefix", "aiq-"));
    let me = ait.as_session(&session);
    let to = match p.action.as_str() {
        "owner" => return to_owner(&p.why, json!({})),
        "split" => {
            me.note(
                id,
                &format!(
                    "triage: proposes a split {MARK}{job}): {}. Why: {}",
                    p.split.join("; "),
                    p.why
                ),
            )?;
            return to_owner(&p.why, json!({"split": p.split}));
        }
        "regate" => match crate::regate::regate_as(repo, cfg, id, &session, Some(job)) {
            Ok(_) => "in_review",
            Err(e) => {
                return to_owner(
                    &format!("its gate-again was refused: {}", e.message),
                    json!({}),
                );
            }
        },
        "decided" => {
            me.note(
                id,
                &format!(
                    "answer: {} {MARK}{job}, from the decisions file: \"{}\")",
                    p.answer, p.rule
                ),
            )?;
            ready(
                &me,
                ait,
                repo,
                cfg,
                id,
                &format!("triage: decided {MARK}{job}): {}", p.why),
            )?
        }
        _ => ready(
            &me,
            ait,
            repo,
            cfg,
            id,
            &format!("triage: {} {MARK}{job}): {}", p.action, p.why),
        )?,
    };
    events::append(
        repo,
        Some(id),
        "triage",
        "applied",
        json!({"job": job, "action": p.action, "why": p.why, "rule": p.rule,
            "answer": p.answer, "stop": stop, "cause": cause, "to": to}),
    )?;
    Ok(row("applied", &p.why))
}

fn ready(
    me: &Ait,
    ait: &Ait,
    repo: &Repo,
    cfg: &Config,
    id: &str,
    why: &str,
) -> Result<&'static str> {
    crate::claims::free_for_owner(ait, repo, cfg, id)?;
    me.call(&["state", id, "ready", "--reason", why, "--force"])?;
    Ok("ready")
}

/// The owner overrules triage job `job`'s ruling: while its issue is not
/// done, it goes back to the owner with the stop triage took; once done
/// (published), a follow-up issue is filed instead.
pub fn overrule(repo: &Repo, cfg: &Config, job: i64) -> Result<Value> {
    let c = db::open()?;
    let found: Option<(String, String)> = c
        .query_row(
            "SELECT issue, data FROM events WHERE project = ?1 AND kind = 'triage'
             AND to_state = 'applied' AND json_extract(data, '$.job') = ?2",
            params![repo.project, job],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .db()?;
    let Some((id, data)) = found else {
        return Err(AiqError::new(
            "NOT_FOUND",
            format!("triage job {job} applied no ruling"),
        ));
    };
    let done_key = format!("overruled:{job}");
    if db::kv_get(&c, &repo.project, &done_key)?.is_some() {
        return Err(AiqError::new(
            "REFUSED",
            format!("triage job {job}'s ruling is already overruled"),
        ));
    }
    let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
    let ait = Ait::new(repo, cfg)?;
    let me = ait.as_session(OWNER);
    let show = ait.fresh(&["show", &id])?;
    let state = show["issue"]["state"].as_str().unwrap_or("");
    let ruling = format!(
        "{} ({})",
        d["action"].as_str().unwrap_or(""),
        d["why"].as_str().unwrap_or("")
    );
    let out = if state == "done" {
        let prefix = id.split('-').next().unwrap_or(&id);
        let v = me.call(&[
            "add",
            prefix,
            &format!("Follow up on {id}: the owner overruled aiq's triage"),
            "--body",
            &format!(
                "{id} was published after aiq's triage job {job} ruled {ruling}. The owner \
                 overruled that ruling: undo or change what it led to."
            ),
            "--state",
            "idea",
        ])?;
        json!({"issue": id, "followup": v["issue"]["id"], "state": "done"})
    } else {
        // A worker that is gone may still hold it (a restart).
        crate::claims::free_for_owner(&ait, repo, cfg, &id)?;
        let fresh = ait.fresh(&["show", &id])?;
        if fresh["claim"]["status"] == "live" {
            return Err(AiqError::new(
                "BUSY",
                format!(
                    "{id} is being worked on by {}: stop that job first, then overrule",
                    fresh["claim"]["session"].as_str().unwrap_or("a session")
                ),
            )
            .next("aiq status"));
        }
        me.note(
            &id,
            &format!("owner: overruled triage job {job}; its ruling does not hold"),
        )?;
        let stop = d["stop"].as_str().unwrap_or("").trim();
        let stop = stop.trim_end_matches("wake: owner").trim_end();
        me.call(&[
            "state",
            &id,
            "blocked",
            "--reason",
            &format!("the owner overruled triage job {job}: {stop} wake: owner"),
            "--force",
        ])?;
        json!({"issue": id, "state": "blocked"})
    };
    db::kv_set(&c, &repo.project, &done_key, "1")?;
    events::append(
        repo,
        Some(&id),
        "owner",
        "overruled",
        json!({"job": job, "reason": format!("overruled triage job {job}: {ruling}")}),
    )?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposals_are_checked() {
        let rules = "- Colours come from the palette file.\n- Flaky network tests: gate again.";
        let p = parse(
            "action: decided\nwhy: the rule covers it\nrule: \"Colours come from the palette file.\"\nanswer: use the palette\n",
        );
        assert_eq!(check(&p, "build", Some(rules)), Ok(()));
        // Only an allowed action, a real rule, and never without a file.
        assert!(check(&p, "review", Some(rules)).is_err());
        assert!(check(&p, "build", None).is_err());
        let made_up = Proposal {
            rule: "colours are free".into(),
            ..parse("action: decided\nwhy: x\nanswer: y")
        };
        assert!(
            check(&made_up, "build", Some(rules))
                .unwrap_err()
                .contains("not in the decisions file")
        );
        let no_why = parse("action: retry");
        assert!(check(&no_why, "fault", None).is_err());
        assert_eq!(
            check(
                &parse("action: retry\nwhy: the machine rebooted"),
                "fault",
                None
            ),
            Ok(())
        );
        assert!(check(&parse("action: split\nwhy: too big"), "build", None).is_err());
        assert_eq!(parse("split: A; B\n").split, ["A", "B"]);
    }
}

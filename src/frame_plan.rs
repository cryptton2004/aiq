//! A planner's output (`plan.txt`), read: one `child:` line per issue,
//! `needs:` lines, or an `answer:` / `owner:` line.
//!
//! A child line may end with a review tier: `child: <title> | <outcome> |
//! <criteria> | review: light`. The planner knows what the child asks:
//! mechanical work (comment wording, renames, a rule a named check proves)
//! needs no deep reviewer, judgement does. Reviews of one project's
//! comment-rule sweeps ran on the deep tier at 2-5M tokens each
//! (2026-12-13..15). aiq files the tier as the child's ait `reviewer`;
//! the review still never runs on the builder's own model, and a
//! high-risk issue still gets its second pass.

use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use serde_json::Value;
use std::path::Path;

/// One planned issue.
#[derive(Debug, Default, PartialEq)]
pub struct Child {
    pub title: String,
    pub outcome: String,
    pub criteria: Vec<String>,
    /// The review tier the planner asked for, as written.
    pub review: Option<String>,
}

/// A planner's output.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub children: Vec<Child>,
    pub needs: Vec<(usize, usize)>,
    pub answer: Option<String>,
    pub owner: Option<String>,
}

/// What the planning brief says about review tiers.
pub const REVIEW_HELP: &str = "A child line may end with `| review: light` when a reviewer \
    only has to confirm mechanical work (comment wording, renames, moves, a rule a named check \
    proves), or `| review: deep` when it must judge behaviour or design. Leave it out for the \
    project's default.";

pub fn parse(text: &str) -> Plan {
    let mut p = Plan::default();
    for l in text.lines() {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let v = v.trim();
        match k.trim().to_lowercase().as_str() {
            "child" => {
                let mut f = v.split('|').map(str::trim);
                let title = f.next().unwrap_or("").to_string();
                let outcome = f.next().unwrap_or("").to_string();
                let criteria: Vec<String> = f
                    .next()
                    .unwrap_or("")
                    .split(';')
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .map(str::to_string)
                    .collect();
                // Only the line's last field, and only as `review: <tier>`:
                // of several, the last wins; other text means none.
                let review = f.next_back().and_then(|x| {
                    let (k, v) = x.split_once(':')?;
                    (k.trim().eq_ignore_ascii_case("review") && !v.trim().is_empty())
                        .then(|| v.trim().to_string())
                });
                if !title.is_empty() && !criteria.is_empty() {
                    p.children.push(Child {
                        title,
                        outcome,
                        criteria,
                        review,
                    });
                }
            }
            "needs" => {
                let n: Vec<usize> = v
                    .split_whitespace()
                    .filter_map(|x| x.parse().ok())
                    .collect();
                if let [a, b] = n[..] {
                    p.needs.push((a, b));
                }
            }
            "answer" if !v.is_empty() => p.answer = Some(v.to_string()),
            "owner" if !v.is_empty() => p.owner = Some(v.to_string()),
            _ => {}
        }
    }
    p
}

/// The reviewer tier to file for `child`: the one it asked for when that
/// is a tier of this project, else none (the default applies).
/// Built-in tiers match in any case; the config's own as spelled.
pub fn reviewer(cfg: &Config, child: &Child) -> Option<String> {
    let t = child.review.as_deref()?;
    let low = t.to_lowercase();
    if ["light", "standard", "deep"].contains(&low.as_str()) {
        return Some(low);
    }
    crate::tiers::is_tier(cfg, t).then(|| t.to_string())
}

/// The frame brief (S6): answer a worker's question, or split an issue into
/// ready child issues with no outcome beyond its own.
pub fn brief(repo: &Repo, cfg: &Config, show: &Value, mode: &str, out: &Path) -> Result<String> {
    let issue = &show["issue"];
    let id = issue["id"].as_str().unwrap_or("");
    let title = issue["title"].as_str().unwrap_or("");
    let body = issue["body"].as_str().unwrap_or("").trim();
    let mut t = format!("# Plan {id}: {title}\n\n");
    if let Some(goal) = cfg.values.get("goal") {
        t.push_str(&format!("Project goal: {goal}\n\n"));
    }
    if let Some(d) = crate::trials::decisions(repo, cfg)? {
        t.push_str(&format!(
            "## Decisions the owner already made\n\n{}\n\nWhen one of these settles a question, \
             answer from it and name it; write `owner:` only when none does.\n\n",
            d.trim_end()
        ));
    }
    t.push_str(&format!(
        "## Outcome\n\n{}\n",
        if body.is_empty() { title } else { body }
    ));
    for c in show["criteria"].as_array().into_iter().flatten() {
        t.push_str(&format!("- {}\n", c["text"].as_str().unwrap_or("")));
    }
    if mode == "question" {
        let q = crate::frame::open_question(show).unwrap_or_default();
        t.push_str(&format!(
            "\n## The question\n\nThe worker building it asked: {q}\n\n## How to finish\n\n\
             Answer it from the repository and the design in your pack. Write to `{}` either\n\
             `answer: <the answer>` or, when only the owner can decide, `owner: <the question for the owner>`. Then stop.\n",
            out.display()
        ));
    } else {
        t.push_str(&format!(
            "\n## How to finish\n\nSplit this outcome into small issues a worker can each build and prove with a test. \
             Together they deliver this outcome and nothing beyond it. Write to `{}` one line per issue, \
             and one line per dependency:\n\n```\nchild: <title> | <outcome, one line> | <criterion>; <criterion>\nneeds: <n> <m>\n```\n\n\
             (`needs: 2 1`: the second needs the first.) {} When only the owner can decide how, \
             write `owner: <the question>` instead. Then stop.\n",
            out.display(),
            crate::frame_plan::REVIEW_HELP
        ));
    }
    t.push_str(&crate::tooling::brief(cfg, &repo.root));
    t.push_str(&crate::checks::brief_line(cfg));
    t.push_str(crate::proofkinds::RULES);
    if let Some(file) = cfg.values.get("prompt.frame") {
        let text = std::fs::read_to_string(repo.root.join(file))
            .map_err(|e| AiqError::config(format!("prompt.frame {file}: {e}")))?;
        t.push('\n');
        t.push_str(text.trim_end());
        t.push('\n');
    }
    Ok(t)
}

/// The parent's `needs` links as `ait add --needs` takes them
/// (`ID[:until]`, comma-separated), or `None` when it has none.
pub fn parent_needs(show: &Value) -> Option<String> {
    let ids: Vec<String> = show["links"]["needs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| {
            let id = n["id"].as_str().filter(|i| !i.is_empty())?;
            Some(match n["until"].as_str() {
                Some(u) if u != "done" && !u.is_empty() => format!("{id}:{u}"),
                _ => id.to_string(),
            })
        })
        .collect();
    (!ids.is_empty()).then(|| ids.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans() {
        let p = parse(
            "child: A | a works | a passes; a is fast\nchild: B | b | b passes\nneeds: 2 1\nnoise\n",
        );
        assert_eq!(p.children.len(), 2);
        assert_eq!(p.children[0].criteria, ["a passes", "a is fast"]);
        assert_eq!(p.children[0].review, None);
        assert_eq!(p.needs, [(2, 1)]);
        assert_eq!(
            parse("owner: which map?").owner.as_deref(),
            Some("which map?")
        );
    }

    #[test]
    fn a_child_may_name_its_review_tier() {
        let cfg = Config::from_text("tier.Quick = claude:haiku").unwrap();
        let p = parse(
            "child: A | a | a holds | review: Light\nchild: B | b | b holds | review: huge\n\
             child: C | c | c holds | review: Quick\nchild: D | d | d holds | review: quick\n\
             child: E | e | e holds | review: light | review: deep\n\
             child: F | f | f holds | review: light | more text\n\
             child: G | g | g holds",
        );
        let r: Vec<Option<String>> = p.children.iter().map(|c| reviewer(&cfg, c)).collect();
        let want = [
            Some("light"),
            None,
            Some("Quick"),
            None,
            Some("deep"),
            None,
            None,
        ];
        assert_eq!(r, want.map(|x| x.map(str::to_string)));
    }

    #[test]
    fn a_child_gets_its_parents_needs_with_their_states() {
        let show = serde_json::json!({"links": {"needs": [
            {"id": "APP-1-00", "until": "done"},
            {"id": "APP-1-01", "until": "in_review"}]}});
        assert_eq!(
            super::parent_needs(&show).as_deref(),
            Some("APP-1-00,APP-1-01:in_review")
        );
        assert_eq!(super::parent_needs(&serde_json::json!({})), None);
    }
}

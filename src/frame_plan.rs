//! A planner's output (`plan.txt`), read: one `child:` line per issue,
//! `needs:` lines, or an `answer:` / `owner:` line.
//!
//! A child line may end with named fields, in any order:
//! `child: <title> | <outcome> | <criteria> | tier: light | risk: high |
//! review: deep`. The planner knows what the child asks, so it picks the
//! build tier (ait `agent`), the risk label and the review tier (ait
//! `reviewer`); a value aiq cannot file is ignored and the default applies.
//! The review still never runs on the builder's own model.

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
    /// The build tier the planner asked for, as written.
    pub tier: Option<String>,
    /// The risk the planner named, as written.
    pub risk: Option<String>,
}

/// A planner's output.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub children: Vec<Child>,
    pub needs: Vec<(usize, usize)>,
    pub answer: Option<String>,
    pub owner: Option<String>,
}

/// What the planning brief says about a child line's named fields.
pub const FIELDS_HELP: &str = "A child line may end with `| review: light` when a reviewer \
    only has to confirm mechanical work (comment wording, renames, moves, a rule a named check \
    proves), or `| review: deep` when it must judge behaviour or design. It may also carry \
    `| tier: light|standard|deep` (the model that builds it) and `| risk: standard|high` \
    (high gets a second review pass), in any order after the criteria. Leave a field out for \
    the project's default.";

/// The named fields a child line may end with.
const FIELDS: [&str; 3] = ["review", "tier", "risk"];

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
                // Named fields are read from the line's end back to the first
                // field that is not one: a repeat counts once (the last
                // wins), and a named field before other text is not read.
                let mut named: [Option<String>; 3] = Default::default();
                for x in f.rev() {
                    let Some((k, v)) = x.split_once(':') else {
                        break;
                    };
                    let (k, v) = (k.trim(), v.trim());
                    let Some(n) = FIELDS.iter().position(|n| k.eq_ignore_ascii_case(n)) else {
                        break;
                    };
                    if v.is_empty() {
                        break;
                    }
                    named[n].get_or_insert_with(|| v.to_string());
                }
                let [review, tier, risk] = named;
                if !title.is_empty() && !criteria.is_empty() {
                    p.children.push(Child {
                        title,
                        outcome,
                        criteria,
                        review,
                        tier,
                        risk,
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

/// The first word of a field's value, lowercased, without trailing
/// punctuation: `Light / medium.` is `light`.
fn word(v: &str) -> String {
    v.split(|c: char| c.is_whitespace() || c == '/')
        .find(|w| !w.is_empty())
        .unwrap_or("")
        .trim_end_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

/// The build tier to file as `child`'s ait `agent`: one of the built-in
/// tiers, else none (the default applies). ait refuses an agent tier it
/// has not configured, and a refused add drops the whole plan.
pub fn agent(child: &Child) -> Option<String> {
    let t = word(child.tier.as_deref()?);
    ["light", "standard", "deep"]
        .contains(&t.as_str())
        .then_some(t)
}

/// The risk label to file for `child` (`high` or `risk-high` is
/// `risk-high`), and the planner's `risk-low`, which is never filed: that
/// label skips the review, and only the owner waives a review.
pub fn risk(child: &Child) -> (Option<String>, Option<String>) {
    let Some(r) = child.risk.as_deref() else {
        return (None, None);
    };
    let w = word(r);
    let w = w.strip_prefix("risk-").unwrap_or(&w);
    match w {
        "standard" | "high" => (Some(format!("risk-{w}")), None),
        "low" => (None, Some("risk-low".into())),
        _ => (None, None),
    }
}

/// The `--labels` words for a child: the tooling words `tag` (as
/// `tooling::labels_for` gives them) and its risk label, in one list,
/// since ait keeps only the last `--labels`.
pub fn labels(tag: &[String], risk: Option<&str>) -> Vec<String> {
    let mut l: Vec<&str> = tag
        .iter()
        .skip_while(|x| *x == "--labels")
        .map(String::as_str)
        .collect();
    l.extend(risk);
    if l.is_empty() {
        return Vec::new();
    }
    vec!["--labels".into(), l.join(",")]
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
            crate::frame_plan::FIELDS_HELP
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
        assert_eq!(p.children[0].tier, None);
        assert_eq!(p.children[0].risk, None);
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
    fn a_child_line_may_carry_tier_risk_and_review() {
        let cfg = Config::from_text("").unwrap();
        let p = parse(
            "child: A | a | a holds; a is fast | tier: light | risk: risk-high | review: deep",
        );
        let c = &p.children[0];
        assert_eq!(c.criteria, ["a holds", "a is fast"]);
        assert_eq!(agent(c).as_deref(), Some("light"));
        assert_eq!(risk(c), (Some("risk-high".into()), None));
        assert_eq!(reviewer(&cfg, c).as_deref(), Some("deep"));
    }

    #[test]
    fn named_fields_count_in_any_order() {
        let p = parse("child: A | a | a holds | review: light | Risk: High. | Tier: Deep / medium");
        let c = &p.children[0];
        assert_eq!(agent(c).as_deref(), Some("deep"));
        assert_eq!(risk(c).0.as_deref(), Some("risk-high"));
        assert_eq!(c.review.as_deref(), Some("light"));
    }

    #[test]
    fn a_line_with_only_review_keeps_the_default_tier_and_no_risk() {
        let c = &parse("child: A | a | a holds | review: light").children[0];
        assert_eq!((agent(c), risk(c)), (None, (None, None)));
        assert_eq!(c.review.as_deref(), Some("light"));
    }

    #[test]
    fn a_name_that_is_not_a_tier_or_risk_is_ignored() {
        let cfg = Config::from_text("tier.Quick = claude:haiku").unwrap();
        let p = parse(
            "child: A | a | a holds | tier: huge | risk: spicy | review: light
             child: B | b | b holds | tier: Quick
             child: C | c | c holds | risk: low
             child: D | d | d holds | tier: light | tier: deep",
        );
        let c = &p.children;
        // A config-only tier is not one ait can file as an agent.
        assert_eq!(
            c.iter().map(agent).collect::<Vec<_>>(),
            [None, None, None, Some("deep".into())]
        );
        assert_eq!(risk(&c[0]), (None, None));
        assert_eq!(reviewer(&cfg, &c[0]).as_deref(), Some("light"));
        // A planner's risk-low is never filed.
        assert_eq!(risk(&c[2]), (None, Some("risk-low".into())));
    }

    #[test]
    fn the_risk_label_joins_the_tooling_label() {
        let t = vec!["--labels".to_string(), "tooling".to_string()];
        assert_eq!(
            labels(&t, Some("risk-high")),
            ["--labels", "tooling,risk-high"]
        );
        assert_eq!(labels(&[], Some("risk-high")), ["--labels", "risk-high"]);
        assert_eq!(labels(&t, None), ["--labels", "tooling"]);
        assert!(labels(&[], None).is_empty());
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

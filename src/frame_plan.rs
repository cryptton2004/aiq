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

use crate::config::Config;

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
                let review = f.find_map(|x| {
                    let (k, v) = x.split_once(':')?;
                    (k.trim().eq_ignore_ascii_case("review") && !v.trim().is_empty())
                        .then(|| v.trim().to_lowercase())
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
pub fn reviewer<'a>(cfg: &Config, child: &'a Child) -> Option<&'a str> {
    child
        .review
        .as_deref()
        .filter(|t| crate::tiers::is_tier(cfg, t))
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
        let cfg = Config::from_text("tier.quick = claude:haiku").unwrap();
        let p = parse(
            "child: A | a | a holds | review: Light\nchild: B | b | b holds | review: huge\n\
             child: C | c | c holds | review: quick",
        );
        let r: Vec<Option<&str>> = p.children.iter().map(|c| reviewer(&cfg, c)).collect();
        assert_eq!(r, [Some("light"), None, Some("quick")]);
    }
}

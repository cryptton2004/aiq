//! `aiq trial lead`: the delegation pilot per arm, counted from each
//! issue's enrolment so that issues which never landed stay in their arm.
//! Spend is every job of the issue and of its reviews; money a job's
//! engine or prices cannot tell is reported as unknown, never as nothing.

use crate::config::{Config, Repo};
use crate::error::Result;
use crate::measures::{Job, events, jobs_between};
use crate::output::Output;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Issues per arm before the report compares spend (the pilot's size).
pub const PILOT: usize = 20;

/// One enrolled issue's outcome.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Issue {
    pub landed: bool,
    pub spend: f64,
    pub unknown_jobs: i64,
    pub jobs: i64,
    pub review_refusals: i64,
    pub gate_reds: i64,
    pub owner_actions: i64,
    pub ceiling_stops: i64,
    pub cut_offs: i64,
    pub recoveries: i64,
    pub delegations: i64,
    pub over_budget: i64,
    pub hours_to_main: Option<f64>,
}

fn of_issue(jobs: &[&Job], prices: &[Value], at: i64, max: i64) -> Issue {
    let mut i = Issue::default();
    for j in jobs.iter().filter(|j| j.started >= at) {
        i.jobs += 1;
        let cost = crate::costs::cost_of(prices, j);
        i.spend += cost.known.unwrap_or(0.0);
        i.unknown_jobs += i64::from(!cost.complete);
        if j.kind != "build" {
            continue;
        }
        let why = j.data["why"].as_str().unwrap_or("");
        i.ceiling_stops += i64::from(crate::meter::limits::at_ceiling(why));
        i.cut_offs += i64::from(why.starts_with(crate::worker::SUBAGENT_CUT));
        i.recoveries += i64::from(j.data["lead"]["recovering"] == true);
        let d = j.data["engine_result"]["run"]["delegations"]
            .as_i64()
            .unwrap_or(0);
        i.delegations += d;
        i.over_budget += i64::from(d > max);
    }
    i
}

/// The spend per landed issue of `issues`: `None` until one landed.
pub fn per_landed(issues: &[&Issue]) -> Option<f64> {
    let landed = issues.iter().filter(|i| i.landed).count();
    (landed > 0).then(|| issues.iter().map(|i| i.spend).sum::<f64>() / landed as f64)
}

/// A 90% interval of [`per_landed`] by resampling whole issues (each with
/// all its attempts), with a fixed seed so the report repeats itself.
pub fn interval(issues: &[&Issue]) -> Option<(f64, f64)> {
    if issues.len() < 2 {
        return None;
    }
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut draws: Vec<f64> = (0..2000)
        .filter_map(|_| {
            let pick: Vec<&Issue> = (0..issues.len())
                .map(|_| issues[(next() % issues.len() as u64) as usize])
                .collect();
            per_landed(&pick)
        })
        .collect();
    if draws.len() < 100 {
        return None;
    }
    draws.sort_by(f64::total_cmp);
    let at = |q: f64| draws[((draws.len() - 1) as f64 * q).round() as usize];
    Some((at(0.05), at(0.95)))
}

/// What the two arms say so far. A job of unknown cost leaves its arm's
/// spend short, which would flatter that arm, so no comparison is made
/// while either arm has one.
pub fn verdict(lead: &[&Issue], control: &[&Issue]) -> String {
    let unknown = |a: &[&Issue]| a.iter().map(|i| i.unknown_jobs).sum::<i64>();
    let (ul, uc) = (unknown(lead), unknown(control));
    let missing = format!(
        "{ul} lead and {uc} control jobs of unknown cost; NEXT: aiq price for their models"
    );
    if lead.len() < PILOT || control.len() < PILOT {
        let note = if ul + uc > 0 {
            format!("; {missing}")
        } else {
            String::new()
        };
        return format!(
            "pilot: feasibility only ({} lead, {} control enrolled; {PILOT} each before spend is compared{note})",
            lead.len(),
            control.len()
        );
    }
    if ul + uc > 0 {
        return format!("inconclusive: incomplete costs ({missing})");
    }
    match (interval(lead), interval(control)) {
        (Some((_, lh)), Some((cl, _))) if lh < cl => "lead arm cheaper per landed issue".into(),
        (Some((ll, _)), Some((_, ch))) if ll > ch => "lead arm dearer per landed issue".into(),
        _ => "inconclusive: the arms' 90% intervals overlap".into(),
    }
}

fn arm_json(arm: &str, issues: &[&Issue]) -> Value {
    let n = issues.len() as f64;
    let sum = |f: &dyn Fn(&Issue) -> i64| issues.iter().map(|i| f(i)).sum::<i64>();
    let landed = issues.iter().filter(|i| i.landed).count();
    let alone = issues
        .iter()
        .filter(|i| i.landed && i.owner_actions == 0)
        .count();
    let mut hours: Vec<f64> = issues.iter().filter_map(|i| i.hours_to_main).collect();
    hours.sort_by(f64::total_cmp);
    let per = |x: i64| (n > 0.0).then_some(x as f64 / n);
    json!({
        "arm": arm, "enrolled": issues.len(), "landed": landed, "open": issues.len() - landed,
        "spend": issues.iter().map(|i| i.spend).sum::<f64>(),
        "spend_per_landed": per_landed(issues), "interval_90": interval(issues),
        "spend_complete": sum(&|i| i.unknown_jobs) == 0,
        "jobs": sum(&|i| i.jobs), "unknown_cost_jobs": sum(&|i| i.unknown_jobs),
        "landed_without_owner": alone,
        "owner_actions_per_landed": (landed > 0).then(|| sum(&|i| i.owner_actions) as f64 / landed as f64),
        "review_refusals_per_issue": per(sum(&|i| i.review_refusals)),
        "gate_reds_per_issue": per(sum(&|i| i.gate_reds)),
        "ceiling_stops": sum(&|i| i.ceiling_stops), "cut_offs": sum(&|i| i.cut_offs),
        "recoveries": sum(&|i| i.recoveries), "delegations": sum(&|i| i.delegations),
        "over_budget_jobs": sum(&|i| i.over_budget),
        "median_hours_to_main": hours.get(hours.len() / 2),
    })
}

/// `aiq trial lead`.
pub fn cmd(repo: &Repo, cfg: &Config) -> Result<Output> {
    let p = repo.project.as_str();
    let prices = crate::telemetry::prices()?;
    let max = cfg.num("lead_max_delegations")? as i64;
    let jobs = jobs_between(p, 0, i64::MAX)?;
    let count = |kind: &str, to: &str| -> Result<BTreeMap<String, Vec<(i64, Value)>>> {
        let mut m: BTreeMap<String, Vec<(i64, Value)>> = BTreeMap::new();
        for (at, issue, d) in events(p, kind, to, 0)? {
            m.entry(issue).or_default().push((at, d));
        }
        Ok(m)
    };
    let published = count("publish", "published")?;
    let refused = count("integrate", "refused")?;
    let owner: BTreeMap<String, Vec<(i64, Value)>> = crate::lead::owner_events(p)?;
    let mut by: BTreeMap<String, Vec<Issue>> = BTreeMap::new();
    for (id, e) in crate::lead::enrolled(p)? {
        let at = e["at"].as_i64().unwrap_or(0);
        let mine: Vec<&Job> = jobs
            .iter()
            .filter(|j| j.issue.as_deref() == Some(&id) || j.data["parent"] == id.as_str())
            .collect();
        let mut i = of_issue(&mine, &prices, at, max);
        let after = |m: &BTreeMap<String, Vec<(i64, Value)>>| -> Vec<Value> {
            m.get(&id)
                .into_iter()
                .flatten()
                .filter(|(t, _)| *t >= at)
                .map(|(_, d)| d.clone())
                .collect()
        };
        let land = published
            .get(&id)
            .into_iter()
            .flatten()
            .map(|(t, _)| *t)
            .find(|t| *t >= at);
        i.landed = land.is_some();
        i.hours_to_main = land.map(|t| (t - at) as f64 / 3_600_000.0);
        for d in after(&refused) {
            match d["cause"].as_str() {
                Some("review") => i.review_refusals += 1,
                Some("gate-red") => i.gate_reds += 1,
                _ => {}
            }
        }
        i.owner_actions = after(&owner).len() as i64;
        let arm = e["arm"].as_str().unwrap_or("control").to_string();
        by.entry(arm).or_default().push(i);
    }
    let refs =
        |arm: &str| -> Vec<&Issue> { by.get(arm).map(|v| v.iter().collect()).unwrap_or_default() };
    let (lead, control) = (refs("lead"), refs("control"));
    let verdict = verdict(&lead, &control);
    let arms = [arm_json("lead", &lead), arm_json("control", &control)];
    let mut t = format!(
        "lead trial: {} (lead_when = {})\n",
        cfg.get("lead_trial", "off"),
        cfg.get("lead_when", "deep")
    );
    for a in &arms {
        let least = if a["spend_complete"] == true {
            ""
        } else {
            "at least "
        };
        let money = |v: &Value| {
            v.as_f64()
                .map_or("unknown".to_string(), |m| format!("{least}${m:.2}"))
        };
        t.push_str(&format!(
            "{}: {} enrolled, {} landed, {} per landed issue, {} delegations, {} cut off, {} jobs of unknown cost\n",
            a["arm"].as_str().unwrap_or(""),
            a["enrolled"],
            a["landed"],
            money(&a["spend_per_landed"]),
            a["delegations"],
            a["cut_offs"],
            a["unknown_cost_jobs"]
        ));
    }
    t.push_str(&format!("{verdict}\n"));
    Ok(Output::new(
        json!({"trial": cfg.get("lead_trial", "off"), "lead_when": cfg.get("lead_when", "deep"),
               "arms": arms, "verdict": verdict, "pilot_size": PILOT}),
        t,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(landed: bool, spend: f64) -> Issue {
        Issue {
            landed,
            spend,
            ..Issue::default()
        }
    }

    #[test]
    fn a_failed_issue_stays_in_its_arms_spend() {
        // 20 landed at $10, against 15 landed at $8 plus 5 that failed
        // after $18 each: per landed, $10 against $14.
        let ordinary: Vec<Issue> = (0..20).map(|_| issue(true, 10.0)).collect();
        let mut lead: Vec<Issue> = (0..15).map(|_| issue(true, 8.0)).collect();
        lead.extend((0..5).map(|_| issue(false, 18.0)));
        let o: Vec<&Issue> = ordinary.iter().collect();
        let l: Vec<&Issue> = lead.iter().collect();
        assert_eq!(per_landed(&o), Some(10.0));
        assert_eq!(per_landed(&l), Some(14.0));
        // Twenty a side is only enough to see that it is not known yet;
        // four times as many tells them apart.
        assert_eq!(
            verdict(&l, &o),
            "inconclusive: the arms' 90% intervals overlap"
        );
        let l4: Vec<&Issue> = l.iter().cycle().take(80).copied().collect();
        assert_eq!(verdict(&l4, &o), "lead arm dearer per landed issue");
        assert!(verdict(&l[..10], &o).starts_with("pilot: feasibility only (10 lead"));
        assert_eq!(per_landed(&[&issue(false, 3.0)]), None);
        let (lo, hi) = interval(&l).unwrap();
        assert!(lo <= 14.0 && 14.0 <= hi, "{lo} {hi}");
    }

    #[test]
    fn a_job_of_unknown_cost_keeps_the_verdict_open() {
        // The lead arm looks far cheaper, but one of its jobs has no price:
        // its spend is short, so no arm is called cheaper.
        let control: Vec<Issue> = (0..80).map(|_| issue(true, 10.0)).collect();
        let mut lead: Vec<Issue> = (0..80).map(|_| issue(true, 2.0)).collect();
        let c: Vec<&Issue> = control.iter().collect();
        let l: Vec<&Issue> = lead.iter().collect();
        assert_eq!(verdict(&l, &c), "lead arm cheaper per landed issue");
        lead[0].unknown_jobs = 1;
        let l: Vec<&Issue> = lead.iter().collect();
        let v = verdict(&l, &c);
        assert!(
            v.starts_with("inconclusive: incomplete costs (1 lead and 0 control jobs"),
            "{v}"
        );
        assert!(verdict(&l[..5], &c).contains("1 lead and 0 control jobs of unknown cost"));
        let json = arm_json("lead", &l);
        assert_eq!(json["spend_complete"], false);
    }
}

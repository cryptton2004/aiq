//! The dashboard's other pages (design §13): Builders (with where the
//! time went), Ship, Gate,
//! Machines, Agents, Cost and DORA. Each page is cards,
//! series and tables, so the page renders them all the same way.

use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::events::now_i64;
use crate::measures::{self, DAY, mins};
use serde_json::{Value, json};

fn card(label: &str, value: impl ToString, note: impl ToString) -> Value {
    json!({"label": label, "value": value.to_string(), "note": note.to_string()})
}

/// The biggest memory users at the window's last peak (crate::topmem).
fn peak_users(samples: &[(i64, Value)]) -> Vec<Value> {
    let Some((at, d)) = samples.iter().rev().find(|(_, d)| d["top"].is_array()) else {
        return Vec::new();
    };
    let rows = d["top"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| vec![t["name"].clone(), t["count"].clone(), t["mb"].clone()])
        .collect();
    vec![table(
        &format!(
            "Biggest memory users at the last peak ({}, memory {}%)",
            crate::holds::clock(*at),
            d["mem"]
        ),
        &["Name", "Processes", "MB"],
        rows,
    )]
}

pub fn table(title: &str, columns: &[&str], rows: Vec<Vec<Value>>) -> Value {
    json!({"title": title, "columns": columns, "rows": rows})
}

/// Main's commits that origin does not have, each with "Push up to here",
/// and "Push all" on the table.
fn push_table(rows: Option<Vec<Value>>) -> Value {
    let Some(rows) = rows else {
        return json!({"title": "Not on GitHub yet", "columns": ["Commit"],
            "rows": [], "note": "no remote main to compare with (origin)"});
    };
    let body: Vec<Vec<Value>> = rows
        .iter()
        .map(|r| {
            vec![
                r[0].clone(),
                r[1].clone(),
                r[2].clone(),
                crate::controls::button("Push up to here", "push", r[0].as_str().unwrap_or("")),
            ]
        })
        .collect();
    let mut t = table(
        "Not on GitHub yet",
        &["Commit", "Subject", "When", ""],
        body,
    );
    if !rows.is_empty() {
        t["action"] = crate::controls::button("Push all", "push", "");
    }
    t["note"] = json!("as of the last fetch or push");
    t
}

pub fn page(repo: &Repo, cfg: &Config, name: &str, range: &str) -> Result<Value> {
    let p = repo.project.as_str();
    let now = now_i64();
    let (from, _) = crate::views_charts::range(p, range, now)?;
    let (title, cards, series, tables): (&str, Vec<Value>, Value, Vec<Value>) = match name {
        // Builders and where their time went: one page (the Time page
        // showed the same charts; its old address answers with this one).
        "builders" | "time" => {
            let jobs = measures::jobs(p, from)?;
            let builds: Vec<&measures::Job> = jobs.iter().filter(|j| j.kind == "build").collect();
            let ok = builds.iter().filter(|j| j.code == Some(0)).count();
            let rows = builds
                .iter()
                .rev()
                .take(40)
                .map(|j| {
                    vec![
                        json!(j.id),
                        json!(j.issue),
                        j.data["engine"].clone(),
                        j.data["model"].clone(),
                        j.data["effort"].clone(),
                        json!(mins(j.ended.unwrap_or(now) - j.started)),
                        json!(
                            j.code
                                .map_or("running or stopped".to_string(), |c| format!("exit {c}"))
                        ),
                        j.data["why"].clone(),
                    ]
                })
                .collect();
            let idle = crate::stalls::idle(repo, cfg)?;
            let split = measures::time_split(p, from)?;
            let slots = measures::idle_hours(p, from)?;
            let parts = split["parts"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|x| {
                    vec![
                        x["name"].clone(),
                        json!(mins(x["ms"].as_i64().unwrap_or(0))),
                        json!(mins(x["job_ms"].as_i64().unwrap_or(0))),
                        json!(mins(x["other_ms"].as_i64().unwrap_or(0))),
                        json!(format!("{}%", x["pct"])),
                    ]
                })
                .collect();
            (
                "Builders",
                vec![
                    card(
                        "Slots",
                        crate::project::capacity::of_cfg(repo, cfg)?.slots,
                        "workers this project may use now (its workers, the machine-wide cap, fair share)",
                    ),
                    card("Builds", builds.len(), "started in the window"),
                    card("Exited cleanly", ok, "exit 0"),
                    card(
                        "Idle now",
                        idle.clone().unwrap_or_else(|| "none".into()),
                        "why slots are idle now",
                    ),
                    card(
                        "Idle slot hours",
                        format!("{:.1}", slots.idle_ready),
                        format!(
                            "with work ready; {} of scheduled slot-hours",
                            slots
                                .idle_ready_pct()
                                .map_or("-".into(), |v| format!("{v:.0}%"))
                        ),
                    ),
                    card(
                        "Idle slot hours",
                        format!("{:.1}", slots.idle_none),
                        "with nothing ready",
                    ),
                    card("Items", split["items"].clone(), "published in the window"),
                    card(
                        "Fair share",
                        format!("{:.0} min", crate::share::share(p)? / 60_000.0),
                        "worker time per weight, 24 h; the lowest project gets a free slot first",
                    ),
                ],
                crate::views_charts::charts(repo, cfg, range, now)?,
                vec![
                    table(
                        "Running now",
                        &["Job", "Issue", "Model", "Running for", ""],
                        crate::controls::running_builds(repo)?,
                    ),
                    table(
                        "Where the time went (items published in the window, in item-hours: items that overlap each count)",
                        &[
                            "Phase",
                            "Total",
                            "A job of the item ran",
                            "Other elapsed",
                            "Share",
                        ],
                        parts,
                    ),
                    table(
                        "Builds",
                        &[
                            "Job", "Issue", "Engine", "Model", "Effort", "Time", "Ended", "Why",
                        ],
                        rows,
                    ),
                ],
            )
        }
        "ship" => {
            let pubs = measures::events(p, "publish", "published", from)?;
            let refused = measures::events(p, "integrate", "refused", from)?;
            let status = crate::status::status(repo, cfg, false)?.json;
            let queue = status["queue"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|q| {
                    vec![
                        q["sha"].clone(),
                        q["subject"].clone(),
                        json!({"chip": q["state"]}),
                        q["reason"].clone(),
                        crate::controls::button("✕", "unqueue", q["sha"].as_str().unwrap_or("")),
                    ]
                })
                .collect();
            let unpushed = crate::controls::unpushed(repo, cfg)?;
            (
                "Ship",
                vec![
                    card("Published", pubs.len(), "in the window"),
                    card("Refused", refused.len(), "at integration"),
                ],
                Value::Null,
                vec![
                    table(
                        "Publish queue",
                        &["Commit", "Subject", "State", "Why", ""],
                        queue,
                    ),
                    push_table(unpushed),
                    table(
                        "Published",
                        &["When", "Issue", "Merge", "Batch of"],
                        pubs.iter()
                            .rev()
                            .take(50)
                            .map(|(at, i, d)| {
                                vec![json!(at), json!(i), d["merge"].clone(), d["batch"].clone()]
                            })
                            .collect(),
                    ),
                    table(
                        "Refused",
                        &["When", "Issue", "Cause", "Why"],
                        refused
                            .iter()
                            .rev()
                            .take(50)
                            .map(|(at, i, d)| {
                                vec![json!(at), json!(i), d["cause"].clone(), d["reason"].clone()]
                            })
                            .collect(),
                    ),
                ],
            )
        }
        "gate" => crate::views_gate::page(repo, cfg, from, now)?,
        "machines" => {
            // The PC's samples are older than a project added later.
            let all = range == "all";
            let s = measures::samples("*", if all { 0 } else { from })?;
            let from = s.first().filter(|_| all).map_or(from, |x| x.0);
            let last = s.last().map(|(_, d)| d.clone()).unwrap_or(Value::Null);
            // The highest reading per bucket over the whole window, by
            // the samples' own times; a bucket with none is a gap.
            let step = crate::chart::fine_step_for(now - from);
            let edges = crate::chart::edges(from, now, step);
            let pick = |k: &str| -> Vec<Value> {
                let pts: Vec<(i64, Option<f64>)> =
                    s.iter().map(|(t, d)| (*t, d[k].as_f64())).collect();
                crate::chart::fold(&edges, &pts, crate::chart::Fold::Max)
            };
            // Windows samples CPU in percent; elsewhere it is the
            // one-minute load average.
            let cpu_unit = if cfg!(windows) { "%" } else { "load" };
            let status = crate::status::status(repo, cfg, false)?.json;
            (
                "Machines",
                vec![
                    card(
                        "PC",
                        crate::telemetry::host(),
                        status["run"]["minutes_ago"]
                            .as_u64()
                            .map_or("aiq run never ticked".into(), |m| {
                                format!("last tick {m} min ago")
                            }),
                    ),
                    card(
                        "CPU",
                        last["cpu"]
                            .as_f64()
                            .map_or("-".into(), |v| format!("{v:.0}")),
                        "load",
                    ),
                    card(
                        "Memory",
                        last["mem"]
                            .as_f64()
                            .map_or("-".into(), |v| format!("{v:.0}%")),
                        "in use",
                    ),
                    card(
                        "Commit",
                        last["commit"]
                            .as_f64()
                            .map_or("-".into(), |v| format!("{v:.0}%")),
                        last["commit_free_mb"]
                            .as_f64()
                            .map_or("promised to programs".into(), |v| {
                                format!("{:.1} GB free", v / 1024.0)
                            }),
                    ),
                    card(
                        "Free disk",
                        last["disk_free_mb"]
                            .as_f64()
                            .map_or("-".into(), |v| format!("{:.1} GB", v / 1024.0)),
                        "where AIQ_HOME is",
                    ),
                    card(
                        "Versions",
                        format!("aiq {}", env!("CARGO_PKG_VERSION")),
                        format!("ait {}", last["ait"].as_str().unwrap_or("?")),
                    ),
                ],
                crate::chart::frame(
                    &edges,
                    step,
                    vec![
                        json!({"name": "CPU", "label": "CPU (highest)", "unit": cpu_unit, "values": pick("cpu")}),
                        json!({"name": "memory %", "label": "memory (highest)", "unit": "%", "values": pick("mem")}),
                        json!({"name": "commit %", "label": "commit (highest)", "unit": "%", "values": pick("commit")}),
                        json!({"name": "worker processes", "label": "jobs starting or running", "unit": "jobs", "values": pick("children")}),
                        json!({"name": "tick ms", "label": "tick (longest)", "unit": "ms", "values": pick("tick_ms")}),
                    ],
                ),
                {
                    let mut tables = peak_users(&s);
                    tables.push(crate::steps::slow_table(&s));
                    tables
                },
            )
        }
        "agents" => {
            let rows = measures::agents(p, from)?
                .into_iter()
                .map(|a| {
                    vec![
                        a["engine"].clone(),
                        a["model"].clone(),
                        a["effort"].clone(),
                        a["kind"].clone(),
                        a["runs"].clone(),
                        json!(format!("{}%", a["pass_rate"])),
                        a["tokens"].clone(),
                        json!(crate::money::shown(&a)),
                    ]
                })
                .collect();
            let n = measures::numbers(repo, cfg, from)?;
            (
                "Agents",
                vec![
                    card("Reviews", n["reviews"].clone(), "blind verify jobs"),
                    card(
                        "Reject rate",
                        n["review_reject_rate"]
                            .as_f64()
                            .map_or("-".into(), |v| format!("{v:.0}%")),
                        "changes requested",
                    ),
                    card(
                        "Findings per lens",
                        n["findings_per_lens"].as_object().map_or("-".into(), |o| {
                            o.iter()
                                .map(|(k, v)| format!("{k} {v}"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        }),
                        "from review verdicts",
                    ),
                ],
                Value::Null,
                vec![table(
                    "Per engine, model, effort and job kind (shown only: aiq does not re-route)",
                    &[
                        "Engine", "Model", "Effort", "Kind", "Runs", "Exit 0", "Tokens", "Money",
                    ],
                    rows,
                )],
            )
        }
        "cost" => {
            let c = crate::costs::cost(p, from)?;
            let li = crate::landed_measures::of(p, from, now)?;
            let n = measures::numbers(repo, cfg, from)?;
            let m = |v: &Value| {
                v.as_i64()
                    .map_or("-".to_string(), |t| format!("{:.2}M", t as f64 / 1e6))
            };
            (
                "Cost",
                [
                    crate::landed_measures::cards(&li),
                    vec![
                        card(
                            "Tokens",
                            m(&n["tokens"]),
                            "every token of the jobs started in the window, cache reads included",
                        ),
                        card(
                            "New tokens",
                            m(&n["new_tokens"]),
                            format!(
                                "fresh input, cache writes and output; {} cache reads",
                                m(&n["cache_read_tokens"])
                            ),
                        ),
                        card(
                            "Money",
                            crate::money::shown(&n),
                            n["money_from"].as_str().unwrap_or(""),
                        ),
                        card(
                            "Per publish",
                            crate::money::per_publish(&n),
                            format!(
                                "{} new tokens, {} in all, over {} publish(es)",
                                m(&n["new_tokens_per_publish"]),
                                m(&n["tokens_per_publish"]),
                                n["published"]
                            ),
                        ),
                    ],
                ]
                .concat(),
                {
                    // Tokens by each job's start, in hours for the last
                    // two days, else UTC days; quiet buckets are zero.
                    let step = crate::chart::step_for(now - from);
                    let edges = crate::chart::edges(from, now, step);
                    let pts: Vec<(i64, Option<f64>)> =
                        serde_json::from_value(c["tokens_at"].clone()).unwrap_or_default();
                    let per = crate::chart::per(step);
                    crate::chart::frame(
                        &edges,
                        step,
                        vec![json!({
                        "name": format!("tokens per {per}"), "unit": "tokens",
                        "values": crate::chart::fold(&edges, &pts, crate::chart::Fold::Sum)})],
                    )
                },
                vec![
                    table(
                        "Costliest jobs",
                        &[
                            "Job",
                            "Kind",
                            "Issue",
                            "Model",
                            "Tokens",
                            "New tokens",
                            "Start-up",
                            "Money",
                        ],
                        c["top"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|j| {
                                vec![
                                    j["job"].clone(),
                                    j["kind"].clone(),
                                    j["issue"].clone(),
                                    j["model"].clone(),
                                    j["tokens"].clone(),
                                    j["new_tokens"].clone(),
                                    j["boot"].clone(),
                                    json!(crate::money::shown(j)),
                                ]
                            })
                            .collect(),
                    ),
                    table(
                        "Costliest issues (reviews and gate time charged to the issue)",
                        &["Issue", "Jobs", "Tokens", "Money", "Gate minutes"],
                        c["issues"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|i| {
                                vec![
                                    i["issue"].clone(),
                                    i["jobs"].clone(),
                                    i["tokens"].clone(),
                                    json!(crate::money::shown(i)),
                                    json!(format!(
                                        "{:.1}",
                                        i["gate_seconds"].as_f64().unwrap_or(0.0) / 60.0
                                    )),
                                ]
                            })
                            .collect(),
                    ),
                    table(
                        "Prices per million tokens",
                        &["Model", "Input", "Output", "Cache read", "Cache write"],
                        c["prices"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|p| {
                                vec![
                                    p["model"].clone(),
                                    p["input"].clone(),
                                    p["output"].clone(),
                                    p["cache_read"].clone(),
                                    p["cache_write"].clone(),
                                ]
                            })
                            .collect(),
                    ),
                ],
            )
        }
        "dora" => {
            let d7 = measures::numbers(repo, cfg, now - 7 * DAY)?;
            let d30 = measures::numbers(repo, cfg, now - 30 * DAY)?;
            let row = |n: &Value| -> Vec<Value> {
                n["dora"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|x| {
                        json!(format!(
                            "{} ({})",
                            x["value"].as_str().unwrap_or("-"),
                            x["grade"].as_str().unwrap_or("-")
                        ))
                    })
                    .collect()
            };
            let mut r7 = vec![json!("7 days")];
            r7.extend(row(&d7));
            let mut r30 = vec![json!("30 days")];
            r30.extend(row(&d30));
            let mut rows = vec![r7, r30];
            let shown = match range {
                "all" => {
                    let all = measures::numbers(repo, cfg, from)?;
                    let mut r = vec![json!("All time")];
                    r.extend(row(&all));
                    rows.push(r);
                    all
                }
                "30d" => d30,
                _ => d7,
            };
            (
                "DORA",
                shown["dora"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|x| {
                        card(
                            x["name"].as_str().unwrap_or(""),
                            x["value"].as_str().unwrap_or("-"),
                            format!(
                                "{} · {}",
                                x["grade"].as_str().unwrap_or("-"),
                                x["note"].as_str().unwrap_or("")
                            ),
                        )
                    })
                    .collect(),
                Value::Null,
                vec![table(
                    "Graded Elite to Low (DORA bands)",
                    &[
                        "Window",
                        "Deploy frequency",
                        "Lead time",
                        "Change failure",
                        "Time to restore",
                    ],
                    rows,
                )],
            )
        }
        other => return Err(AiqError::new("NOT_FOUND", format!("no page '{other}'"))),
    };
    let mut out = json!({"project": p, "page": name, "title": title, "range": range, "from_ms": from,
        "cards": cards, "series": series, "tables": tables});
    // Machines' record is the PC's, which may be older than the project's.
    if name == "machines" && out["series"]["from_ms"].is_i64() {
        out["from_ms"] = out["series"]["from_ms"].clone();
    }
    if name == "gate" {
        let budget = cfg.num("gate_budget_minutes")?;
        out["steps"] = crate::gate_trend::view(p, from, now, budget)?;
    }
    Ok(out)
}

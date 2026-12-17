//! Local telemetry (design §11): nothing leaves the PC. `aiq run` writes a
//! sample a minute (the machine under project `*`, then each project);
//! `aiq price` keeps the owner's prices per model so the dashboard shows
//! money as well as tokens; `aiq marker` names a moment or range on the
//! charts; `aiq stats` exports the numbers the dashboard shows.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::{AiqError, Result};
use crate::events::now_i64;
use crate::output::Output;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

const MINUTE: i64 = 60_000;

/// CPU, memory in use (%), commit and free disk (MB) where `dir` lives;
/// any of them `null` when it cannot be read. Windows reads them inside
/// aiq; Linux reads `/proc` and runs `df`.
fn machine(dir: &Path) -> Value {
    #[cfg(windows)]
    {
        let mem = crate::machine_win::memory().ok();
        let disk = crate::machine_win::mounts()
            .ok()
            .and_then(|m| free_on(dir, &m));
        windows_fields(mem, crate::probe::cpu(), disk)
    }
    #[cfg(not(windows))]
    linux_machine(dir)
}

/// The Windows sample from `(physical total, free, commit limit, commit
/// free)` bytes, CPU % and free disk bytes: unknown parts are `null`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_fields(
    mem: Option<(u64, u64, u64, u64)>,
    cpu: Option<f64>,
    disk: Option<u64>,
) -> Value {
    let pct = |free: u64, total: u64| ((1.0 - free as f64 / total as f64) * 100.0).round();
    let mb = |b: u64| (b as f64 / 1_048_576.0).round();
    let (mut m, mut c, mut cf) = (Value::Null, Value::Null, Value::Null);
    if let Some((pt, pf, ct, cfree)) = mem {
        if pt > 0 && pf <= pt {
            m = json!(pct(pf, pt));
        }
        if ct > 0 && cfree <= ct {
            c = json!(pct(cfree, ct));
            cf = json!(mb(cfree));
        }
    }
    json!({"cpu": cpu.map(f64::round), "mem": m, "commit": c, "commit_free_mb": cf,
        "disk_free_mb": disk.map(mb)})
}

/// Bytes free on the volume holding `dir`: the mount point that is the
/// longest prefix of it, by path components, ignoring case.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn free_on(dir: &Path, mounts: &[(String, u64)]) -> Option<u64> {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let words = |p: &Path| -> Vec<String> {
        p.to_string_lossy()
            .trim_start_matches(r"\\?\")
            .split(['/', '\\'])
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let d = words(&dir);
    mounts
        .iter()
        .filter_map(|(at, free)| {
            let m = words(Path::new(at));
            (!m.is_empty() && d.starts_with(&m)).then_some((m.len(), *free))
        })
        .max_by_key(|(n, _)| *n)
        .map(|(_, f)| f)
}

/// `+HH:MM` for an offset in seconds east of UTC.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn offset_text(secs: i32) -> String {
    let sign = if secs < 0 { '-' } else { '+' };
    let m = secs.unsigned_abs() / 60;
    format!("{sign}{:02}:{:02}", m / 60, m % 60)
}

#[cfg(not(windows))]
fn linux_machine(dir: &Path) -> Value {
    let log = dir.join("sample.log");
    let words: Vec<String> = vec!["df".into(), "-Pk".into(), ".".into()];
    let ran = crate::proc::command(&words, dir)
        .and_then(|c| crate::proc::run_logged(c, &log, Duration::from_secs(20), &mut |_| Ok(())));
    let text = match ran {
        Ok(e) if e.code == Some(0) => std::fs::read_to_string(&log).unwrap_or_default(),
        _ => String::new(),
    };
    // df -Pk: the second line's fourth number is the free space in KB.
    let free = text
        .lines()
        .nth(1)
        .map(nums)
        .and_then(|n| n.get(2).copied())
        .map(|k| (k / 1024.0).round());
    let load = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|l| l.split_whitespace().next()?.parse::<f64>().ok());
    let strict =
        std::fs::read_to_string("/proc/sys/vm/overcommit_memory").is_ok_and(|v| v.trim() == "2");
    let mut v = meminfo(
        &std::fs::read_to_string("/proc/meminfo").unwrap_or_default(),
        strict,
    );
    v["cpu"] = json!(load);
    v["disk_free_mb"] = json!(free);
    v
}

#[cfg_attr(windows, allow(dead_code))]
fn nums(s: &str) -> Vec<f64> {
    s.split_whitespace()
        .filter_map(|w| w.trim_end_matches('%').parse().ok())
        .collect()
}

/// Memory and commit from `/proc/meminfo`. Commit is only a limit under
/// strict overcommit (`vm.overcommit_memory = 2`); otherwise its free part
/// is left unknown, so no hold reads it.
#[cfg_attr(windows, allow(dead_code))]
pub fn meminfo(m: &str, strict: bool) -> Value {
    let get = |k: &str| {
        m.lines()
            .find(|l| l.starts_with(k))
            .and_then(|l| nums(l).first().copied())
    };
    let mem = match (get("MemTotal:"), get("MemAvailable:")) {
        (Some(t), Some(a)) if t > 0.0 => json!(((1.0 - a / t) * 100.0).round()),
        _ => Value::Null,
    };
    let (commit, free) = match (get("CommitLimit:"), get("Committed_AS:")) {
        (Some(l), Some(u)) if l > 0.0 => (
            json!(((u / l) * 100.0).round()),
            if strict {
                json!(((l - u).max(0.0) / 1024.0).round())
            } else {
                Value::Null
            },
        ),
        _ => (Value::Null, Value::Null),
    };
    json!({"mem": mem, "commit": commit, "commit_free_mb": free})
}

/// How long one sample may take in all. A stage that would start after
/// it is skipped and named in the sample, so a slow PC shows as gaps in
/// the numbers, never as a stalled `aiq run` (2026-12-04: samples went
/// missing for up to 26 minutes).
const BUDGET: Duration = Duration::from_secs(30);
/// How long one ait call of a sample may take.
const AIT_LIMIT: Duration = Duration::from_secs(20);

/// One sample a minute, at most: the machine, then each project's own
/// numbers (builders, waits on the owner, paused, breaker). `tick_ms` is
/// how long the longest tick since the last sample took. The machine's
/// CPU, memory and disk come first (the memory hold reads them, so they
/// must be current), then aiq.db, then ait, each ait call given at most
/// what is left of the budget, and only while `stop` is not set. Each row
/// says how long its stages took, which were skipped, and any stage's
/// error. `Ok(false)` when no sample was due.
pub fn sample(
    projects: &[(&Repo, Config)],
    tick_ms: i64,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<bool> {
    let c = db::open()?;
    let now = now_i64();
    let last = db::kv_get(&c, "*", "sample_last")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    if now - last < MINUTE {
        return Ok(false);
    }
    let start = std::time::Instant::now();
    let left = || !stop.load(std::sync::atomic::Ordering::Relaxed) && start.elapsed() < BUDGET;
    let home = crate::home::dir()?;
    let ms = |t: std::time::Instant| t.elapsed().as_millis() as i64;
    let children: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE state IN ('starting', 'running')",
            [],
            |r| r.get(0),
        )
        .db()?;
    let mut m = json!({"children": children, "tick_ms": tick_ms, "host": host(),
        "aiq": env!("CARGO_PKG_VERSION")});
    // The slowest tick half since the last sample, step by step.
    if let Some(s) = crate::steps::take_slowest() {
        m["tick_steps"] = s;
    }
    let mut took = serde_json::Map::new();
    let mut skipped: Vec<&str> = Vec::new();
    // The machine first: one OS call, bounded on its own.
    let t = std::time::Instant::now();
    let mm = machine(&home);
    for k in ["cpu", "mem", "disk_free_mb", "commit", "commit_free_mb"] {
        m[k] = mm[k].clone();
    }
    took.insert("machine".into(), json!(ms(t)));
    // At a peak, who uses the memory: once per 10 minutes, in the budget.
    let peak = m["mem"].as_f64().is_some_and(|v| v >= crate::topmem::PEAK);
    let top_last = db::kv_get(&c, "*", "top_last")?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    if peak && now - top_last >= crate::topmem::EVERY_MS && left() {
        let t = std::time::Instant::now();
        let top = crate::topmem::snapshot();
        if !top.is_empty() {
            m["top"] = json!(top);
            db::kv_set(&c, "*", "top_last", &now.to_string())?;
        }
        took.insert("top".into(), json!(ms(t)));
    }
    // No ait call outlives the sample's budget.
    let limit = || AIT_LIMIT.min(BUDGET.saturating_sub(start.elapsed()));
    // Each project: its numbers from aiq.db.
    let mut rows: Vec<Value> = Vec::new();
    for (repo, cfg) in projects {
        let t = std::time::Instant::now();
        let mut d = json!({});
        let db_part = (|| -> Result<Value> {
            let builds: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND kind = 'build'
                     AND state IN ('starting', 'running')",
                    params![repo.project],
                    |r| r.get(0),
                )
                .db()?;
            Ok(json!({"builds": builds, "cap": cfg.num("workers")?,
                "paused": crate::peak::paused(repo)?.is_some(),
                "peak": crate::peak::hold(repo, cfg, 0)?.is_some(),
                "breaker": crate::breaker::open(repo, cfg)?.is_some()}))
        })();
        match db_part {
            Ok(v) => d = v,
            Err(e) => d["error"] = json!(e.message),
        }
        d["took_ms"] = json!({"db": ms(t)});
        rows.push(d);
    }
    // Then ait: waits on the owner and ready work, each call bounded.
    for ((repo, cfg), d) in projects.iter().zip(rows.iter_mut()) {
        if !left() {
            d["skipped"] = json!(["ait"]);
            continue;
        }
        let t = std::time::Instant::now();
        match crate::ait::Ait::new(repo, cfg).map(|a| a.within(limit())) {
            Ok(ait) => {
                d["waits"] = json!(crate::dispatch::needs_you(&ait, repo).ok());
                let ready = crate::offer::build(&ait, repo, cfg, None, false)
                    .ok()
                    .map(|v| v.iter().filter(|i| i["type"] != "review").count());
                d["ready"] = json!(ready);
                let paused = d["paused"] == true;
                let _ = crate::share::set_demand(&repo.project, !paused && ready.unwrap_or(0) > 0);
            }
            Err(e) => d["error"] = json!(e.message),
        }
        d["took_ms"]["ait"] = json!(ms(t));
    }
    if left() {
        let t = std::time::Instant::now();
        if let Some((r, cfg)) = projects.first()
            && let Ok(v) =
                crate::ait::Ait::new(r, cfg).and_then(|a| a.within(limit()).call(&["version"]))
        {
            m["ait"] = v["version"].clone();
        }
        took.insert("ait".into(), json!(ms(t)));
    } else {
        skipped.push("ait");
    }
    m["took_ms"] = Value::Object(took);
    if !skipped.is_empty() {
        m["skipped"] = json!(skipped);
    }
    // The rows and the time of the sample land together, or not at all.
    let tx = c.unchecked_transaction().db()?;
    db::kv_set(&tx, "*", "sample_last", &now.to_string())?;
    tx.execute(
        "INSERT INTO samples (at_ms, project, data) VALUES (?1, '*', ?2)",
        params![now, m.to_string()],
    )
    .db()?;
    for ((repo, _), d) in projects.iter().zip(&rows) {
        tx.execute(
            "INSERT INTO samples (at_ms, project, data) VALUES (?1, ?2, ?3)",
            params![now, repo.project, d.to_string()],
        )
        .db()?;
    }
    tx.commit().db()?;
    Ok(true)
}

/// This PC's name.
pub fn host() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|h| !h.is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|h| h.trim().to_string())
        })
        .unwrap_or_else(|| "this PC".to_string())
}

/// `aiq price [<model> <input> <output> [<cache read> [<cache write>]]]`:
/// prices in money per million tokens, as the owner enters them.
pub fn cmd_price(args: &[String]) -> Result<Output> {
    let c = db::open()?;
    if let Some((model, rest)) = args.split_first() {
        let n: Vec<f64> = rest
            .iter()
            .map(|v| {
                v.parse::<f64>()
                    .map_err(|_| AiqError::usage(format!("'{v}' is not a price")))
            })
            .collect::<Result<_>>()?;
        if n.len() < 2 || n.len() > 4 {
            return Err(AiqError::usage(
                "aiq price <model> <input per M> <output per M> [<cache read per M> [<cache write per M>]]",
            ));
        }
        c.execute(
            "INSERT INTO prices (model, input_per_m, output_per_m, cache_read_per_m, cache_write_per_m)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(model) DO UPDATE SET
             input_per_m = ?2, output_per_m = ?3, cache_read_per_m = ?4, cache_write_per_m = ?5",
            params![
                model,
                n[0],
                n[1],
                n.get(2).copied().unwrap_or(n[0] / 10.0),
                n.get(3).copied().unwrap_or(n[0] * 1.25)
            ],
        )
        .db()?;
    }
    let list = prices()?;
    let text: String = list
        .iter()
        .map(|p| {
            format!(
                "{}: input {} output {} cache read {} cache write {} per million tokens\n",
                p["model"].as_str().unwrap_or(""),
                p["input"],
                p["output"],
                p["cache_read"],
                p["cache_write"]
            )
        })
        .collect();
    Ok(Output::new(
        json!({"prices": list}),
        if text.is_empty() {
            "no prices yet: aiq price <model> <input per M> <output per M>".to_string()
        } else {
            text
        },
    ))
}

pub fn prices() -> Result<Vec<Value>> {
    let c = db::open()?;
    let mut st = c
        .prepare("SELECT model, input_per_m, output_per_m, cache_read_per_m, cache_write_per_m FROM prices ORDER BY model")
        .db()?;
    st.query_map([], |r| {
        Ok(
            json!({"model": r.get::<_, String>(0)?, "input": r.get::<_, f64>(1)?,
            "output": r.get::<_, f64>(2)?, "cache_read": r.get::<_, f64>(3)?,
            "cache_write": r.get::<_, f64>(4)?}),
        )
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// The money one job cost, from its engine's own usage line and the
/// owner's price for its model (a price whose name is contained in the
/// model name counts, so `sonnet` prices `claude-sonnet-...`); `None`
/// without a price.
pub fn job_cost(prices: &[Value], model: &str, usage: &Value) -> Option<f64> {
    // No usage recorded is unknown, not free.
    if model.is_empty() || !usage.is_object() {
        return None;
    }
    let p = prices.iter().find(|p| {
        p["model"]
            .as_str()
            .is_some_and(|m| !m.is_empty() && model.contains(m))
    })?;
    let n = |k: &str| usage[k].as_f64().unwrap_or(0.0);
    let f = |k: &str| p[k].as_f64().unwrap_or(0.0);
    Some(
        (n("input_tokens") * f("input")
            + n("output_tokens") * f("output")
            + n("cache_read_input_tokens") * f("cache_read")
            + n("cache_creation_input_tokens") * f("cache_write"))
            / 1_000_000.0,
    )
}

/// `aiq marker add <name> [--minutes n] | aiq marker list`: a named moment
/// (or a range of `n` minutes from now) on every chart of this project.
pub fn cmd_marker(repo: &Repo, args: &[String], minutes: Option<&str>) -> Result<Output> {
    match args.split_first() {
        Some((sub, rest)) if sub == "add" => {
            let name = rest.join(" ");
            if name.trim().is_empty() {
                return Err(AiqError::usage("aiq marker add <name> [--minutes n]"));
            }
            let until = match minutes {
                Some(m) => Some(
                    now_i64()
                        + m.parse::<i64>()
                            .map_err(|_| AiqError::usage("--minutes takes a number"))?
                            * MINUTE,
                ),
                None => None,
            };
            add_marker(repo, &name, until)?;
        }
        Some((sub, _)) if sub == "list" => {}
        _ => {
            return Err(AiqError::usage(
                "aiq marker add <name> [--minutes n] | aiq marker list",
            ));
        }
    }
    let list = markers(&repo.project, 0)?;
    let text: String = list
        .iter()
        .map(|m| format!("{} {}\n", m["at_ms"], m["name"].as_str().unwrap_or("")))
        .collect();
    Ok(Output::new(json!({"markers": list}), text))
}

pub fn add_marker(repo: &Repo, name: &str, until: Option<i64>) -> Result<()> {
    let c = db::open()?;
    c.execute(
        "INSERT INTO markers (project, name, at_ms, until_ms) VALUES (?1, ?2, ?3, ?4)",
        params![repo.project, name, now_i64(), until],
    )
    .db()?;
    crate::events::append(repo, None, "marker", "added", json!({"reason": name}))
}

pub fn markers(project: &str, since: i64) -> Result<Vec<Value>> {
    let c = db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, project, name, at_ms, until_ms FROM markers
             WHERE (project = ?1 OR ?1 = '') AND COALESCE(until_ms, at_ms) >= ?2 ORDER BY at_ms",
        )
        .db()?;
    st.query_map(params![project, since], |r| {
        Ok(
            json!({"id": r.get::<_, i64>(0)?, "project": r.get::<_, String>(1)?,
            "name": r.get::<_, String>(2)?, "at_ms": r.get::<_, i64>(3)?,
            "until_ms": r.get::<_, Option<i64>>(4)?}),
        )
    })
    .db()?
    .collect::<rusqlite::Result<Vec<_>>>()
    .db()
}

/// `7d`, `24h`, `30m` as milliseconds.
pub fn span(s: &str) -> Result<i64> {
    let (n, unit) = s.split_at(s.len().saturating_sub(1));
    let n: i64 = n
        .parse()
        .map_err(|_| AiqError::usage(format!("'{s}' is not a span like 7d, 24h or 30m")))?;
    Ok(n * match unit {
        "d" => 24 * 60 * MINUTE,
        "h" => 60 * MINUTE,
        "m" => MINUTE,
        _ => {
            return Err(AiqError::usage(format!(
                "'{s}' is not a span like 7d, 24h or 30m"
            )));
        }
    })
}

/// `aiq stats [--since 7d] [--project p]`: the dashboard's numbers as JSON.
pub fn cmd_stats(projects: &[(Repo, Config)], since: Option<&str>) -> Result<Output> {
    let from = now_i64() - span(since.unwrap_or("7d"))?;
    let mut rows = Vec::new();
    let mut text = String::new();
    for (repo, cfg) in projects {
        let n = crate::measures::numbers(repo, cfg, from)?;
        text.push_str(&format!(
            "{}: {} published, {} refused, {} jobs, {} tokens{}\n",
            repo.project,
            n["published"],
            n["refused"],
            n["jobs"],
            n["tokens"],
            n["money"]
                .as_f64()
                .map(|m| format!(", about {m:.2} in money"))
                .unwrap_or_default()
        ));
        let spend: Vec<String> = n["tokens_by_spend"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| match v["per_publish"].as_i64() {
                Some(p) => format!("{k} {p}"),
                None => format!("{k} {} (nothing published)", v["tokens"]),
            })
            .collect();
        if !spend.is_empty() {
            text.push_str(&format!(
                "  tokens per publish by spend: {}; {}% of all tokens were cache reads\n",
                spend.join(", "),
                n["cache_read_pct"].as_f64().map_or(0.0, f64::round)
            ));
        }
        let attempts: Vec<String> = n["build_tokens_by_attempt"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| {
                let name = if a["attempt"] == 1 {
                    "first build".to_string()
                } else {
                    format!(
                        "attempt {}",
                        a["attempt"]
                            .as_str()
                            .map_or_else(|| a["attempt"].to_string(), str::to_string)
                    )
                };
                format!(
                    "{name} {} median ({} jobs, {} in all)",
                    a["median"], a["jobs"], a["tokens"]
                )
            })
            .collect();
        if !attempts.is_empty() {
            text.push_str(&format!(
                "  build tokens per attempt: {}\n",
                attempts.join("; ")
            ));
        }
        rows.push(n);
    }
    Ok(Output::new(
        json!({"since_ms": from, "projects": rows}),
        text,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_read_commit_where_it_is_a_limit() {
        // Commit 41.8 of 42.7 GB in use, physical memory 85% in use.
        const KB: u64 = 1024;
        let v = windows_fields(
            Some((
                33_340_000 * KB,
                4_878_000 * KB,
                44_774_195 * KB,
                943_718 * KB,
            )),
            Some(12.4),
            Some(134_217_728_000),
        );
        assert_eq!(v["mem"], 85.0);
        assert_eq!(v["commit"], 98.0);
        assert_eq!(v["commit_free_mb"], 922.0);
        assert_eq!(v["cpu"], 12.0);
        assert_eq!(v["disk_free_mb"], 128_000.0);
        // Unread or impossible parts are unknown, never zero.
        let v = windows_fields(Some((0, 0, 10, 20)), None, None);
        for k in ["mem", "commit", "commit_free_mb", "cpu", "disk_free_mb"] {
            assert!(v[k].is_null(), "{k}");
        }
        assert!(windows_fields(None, None, None)["mem"].is_null());
        let mounts = vec![
            (r"C:\".to_string(), 10),
            (r"D:\".to_string(), 20),
            (r"C:\mnt\vol".to_string(), 30),
        ];
        assert_eq!(free_on(Path::new(r"c:\Users\me\aiq"), &mounts), Some(10));
        assert_eq!(free_on(Path::new(r"C:\mnt\vol\x"), &mounts), Some(30));
        assert_eq!(free_on(Path::new(r"C:\mnt\volume"), &mounts), Some(10));
        assert_eq!(free_on(Path::new(r"E:\x"), &mounts), None);
        assert_eq!(offset_text(7200), "+02:00");
        assert_eq!(offset_text(-12_600), "-03:30");
        let m = "MemTotal: 16000000 kB\nMemAvailable: 4000000 kB\n\
                 CommitLimit: 10000000 kB\nCommitted_AS: 9000000 kB\n";
        let v = meminfo(m, true);
        assert_eq!(
            (v["mem"].clone(), v["commit"].clone()),
            (json!(75.0), json!(90.0))
        );
        assert_eq!(v["commit_free_mb"], json!(977.0));
        // Not strict overcommit: commit is no limit, so no free figure.
        assert!(meminfo(m, false)["commit_free_mb"].is_null());
    }
}

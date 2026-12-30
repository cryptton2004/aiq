//! Exact test names (design §3). When a project sets `test_keys`, the
//! command that prints its tests' names as its gate writes them, a `test:`
//! key must be one of those names, checked when the work is submitted and
//! again after the gate, with no guessing at what a builder meant.
//!
//! A key holds when it is, exactly: a listed name; a listed name without a
//! parameterised row's arguments (`C.M` for `C.M(1,"a")`, the way to cite
//! a row); or a whole class, the part of a listed test before its last
//! `.`. A row cited with its arguments is that row, or its test where the
//! names leave rows out. A key with more namespace in front of exactly one of these is the
//! same test spelt longer: aiq stores the listed name ([`shorten`]). Any
//! other key goes back to its builder with the names like it, which are
//! only shown, never applied.
//!
//! A criterion whose test key did not hold keeps a test: aiq remembers it,
//! and a later submit that cites no test there (a commit instead) is
//! refused, for every project.

mod kept;

use crate::config::{Config, Repo};
use crate::error::Result;
use crate::{db, events, proc, proof, testkeys};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// The `test_keys` command, when the project sets one.
pub fn command(cfg: &Config) -> Option<&str> {
    cfg.values
        .get("test_keys")
        .map(|c| c.trim())
        .filter(|c| !c.is_empty())
}

/// Does `key` name tests in `names` exactly (a name, a name without its
/// row's arguments, or the whole class of one)?
pub fn holds(key: &str, names: &[String]) -> bool {
    let named = |key: &str| {
        names.iter().any(|p| {
            let m = proof::method(p);
            p == key || m == key || m.rsplit_once('.').is_some_and(|(c, _)| c == key)
        })
    };
    if key.is_empty() || named(key) {
        return !key.is_empty();
    }
    // A row of a test whose rows the names leave out.
    let m = proof::method(key);
    proof::row(key).is_some()
        && names.iter().any(|p| p == m)
        && !names.iter().any(|p| p != m && proof::method(p) == m)
}

/// The listed name `key` means when it only has more namespace in front:
/// what is left after cutting at a `.` holds, and no other cut does. Never
/// a class when what was cut ends in a listed class: then the key is a
/// method of that one, which is not there.
fn cut(key: &str, names: &[String]) -> Option<String> {
    if holds(key, names) {
        return None;
    }
    // A row's arguments may hold dots of their own.
    let end = key.find('(').unwrap_or(key.len());
    let mut fits = key[..end]
        .match_indices('.')
        .map(|(i, _)| &key[i + 1..])
        .filter(|t| holds(t, names));
    let (Some(one), None) = (fits.next(), fits.next()) else {
        return None;
    };
    let listed = names.iter().any(|p| proof::method(p) == proof::method(one));
    let front = key[..key.len() - one.len()].trim_end_matches('.');
    let class = front.rsplit('.').next().unwrap_or(front);
    let of_class = names.iter().any(|p| {
        let m = proof::method(p).rsplit_once('.').map(|(c, _)| c);
        m.is_some_and(|c| c.rsplit('.').next() == Some(class))
    });
    (listed || !of_class).then(|| one.to_string())
}

/// The criteria with every key [`cut`] to its listed name, and what
/// changed, by criterion.
pub fn shorten(
    criteria: &[Value],
    names: &[String],
) -> (Vec<Value>, Vec<(String, testkeys::Resolved)>) {
    let mut out = criteria.to_vec();
    let mut fixes = Vec::new();
    for c in &mut out {
        let mut evidence = c["evidence"].as_str().unwrap_or("").to_string();
        let mut repointed = Vec::new();
        // Last key first, so the places of the others stay right.
        let keys: Vec<(usize, String)> = proof::keys(&evidence, "test")
            .iter()
            .map(|k| {
                (
                    k.as_ptr() as usize - evidence.as_ptr() as usize,
                    k.to_string(),
                )
            })
            .collect();
        for (at, k) in keys.into_iter().rev() {
            if let Some(short) = cut(&k, names) {
                evidence.replace_range(at..at + k.len(), &short);
                repointed.insert(0, (k, short));
            }
        }
        if !repointed.is_empty() {
            c["evidence"] = json!(evidence);
            let fix = testkeys::Resolved {
                evidence,
                repointed,
                unheld: Vec::new(),
            };
            fixes.push((c["n"].to_string(), fix));
        }
    }
    (out, fixes)
}

/// The `test:` keys of the criteria that do not hold against `names`,
/// each as its criterion's number and `criterion <n>: ...` with up to five
/// names like it.
pub fn unheld(criteria: &[Value], names: &[String], what: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for c in criteria {
        for k in proof::keys(c["evidence"].as_str().unwrap_or(""), "test") {
            if holds(k, names) {
                continue;
            }
            let near = testkeys::near(k, names, 5);
            out.push((
                c["n"].to_string(),
                format!(
                    "criterion {}: test:{k} is not a name {what}; {}",
                    c["n"],
                    if near.is_empty() {
                        "no name is like it".to_string()
                    } else {
                        format!("names like it: {}", near.join(", "))
                    }
                ),
            ));
        }
    }
    out
}

fn cited_key(id: &str) -> String {
    format!("test_cited:{id}")
}

/// Remembers that criteria `ns` of `id` cited a test that did not hold:
/// they must cite a test again, not trade it for weaker proof.
pub fn remember(repo: &Repo, id: &str, ns: &[String]) -> Result<()> {
    let c = db::open()?;
    let mut all: Vec<String> = db::kv_get(&c, &repo.project, &cited_key(id))?
        .unwrap_or_default()
        .split(',')
        .filter(|n| !n.is_empty())
        .map(String::from)
        .collect();
    for n in ns {
        if !all.contains(n) {
            all.push(n.clone());
        }
    }
    db::kv_set(&c, &repo.project, &cited_key(id), &all.join(","))
}

/// The criteria of `id` that must keep a test ([`remember`]ed).
pub fn held(repo: &Repo, id: &str) -> Result<Vec<String>> {
    let c = db::open()?;
    Ok(db::kv_get(&c, &repo.project, &cited_key(id))?
        .unwrap_or_default()
        .split(',')
        .filter(|n| !n.is_empty())
        .map(String::from)
        .collect())
}

/// Why the criteria do not hold for a criterion [`remember`]ed: it cites no
/// test now. `None` when each still does.
pub fn kept_refusal(repo: &Repo, id: &str, criteria: &[Value]) -> Result<Option<String>> {
    let c = db::open()?;
    let Some(ns) = db::kv_get(&c, &repo.project, &cited_key(id))? else {
        return Ok(None);
    };
    let lost: Vec<&str> = ns
        .split(',')
        .filter(|n| {
            criteria.iter().any(|c| {
                n.parse::<u64>().ok() == c["n"].as_u64()
                    && proof::keys(c["evidence"].as_str().unwrap_or(""), "test").is_empty()
            })
        })
        .collect();
    Ok((!lost.is_empty()).then(|| {
        format!(
            "criteria {} cited a test that did not hold and now cite none; cite the test that \
             proves each (a commit or other proof does not replace it)",
            lost.join(", ")
        )
    }))
}

/// Why the criteria's `test:` keys do not hold against the names the
/// project's `test_keys` prints in `dir`, or `None`. A command that failed,
/// ran out of time or printed nothing is a `test_keys failed` event with
/// its error line, and the names [`kept`] stand in for its own. A pass is
/// remembered for the same tip and keys, so a build held for a full review
/// lane does not list again each tick; a failure too, with one more try
/// after `RETRY_MINUTES`, and a command that fails for several issues is
/// paused (`health`).
pub fn refusal(
    repo: &Repo,
    cfg: &Config,
    id: &str,
    tip: &str,
    criteria: &[Value],
    dir: &Path,
) -> Result<Option<String>> {
    let Some(line) = command(cfg) else {
        return Ok(None);
    };
    let cited = proof::cited_tests(criteria);
    if cited.is_empty() {
        return Ok(None);
    }
    let print = print_of(line, tip, &cited);
    let mark = format!("test_keys_ok:{id}");
    let c = db::open()?;
    if db::kv_get(&c, &repo.project, &mark)?.as_deref() == Some(print.as_str()) {
        return Ok(None);
    }
    let bad: Value = db::kv_get(&c, &repo.project, &bad_mark(id))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .filter(|v: &Value| v["print"] == print.as_str())
        .unwrap_or(Value::Null);
    let again = bad["at"].as_i64().unwrap_or(0)
        + RETRY_MINUTES * i64::try_from(crate::worker::minute_ms()).unwrap_or(60_000);
    let settle = |tries| stand_in((repo, cfg), id, tip, criteria, line, tries);
    if !bad.is_null() && (bad["tries"].as_u64() >= Some(2) || events::now_i64() < again) {
        // The names kept already held for these keys.
        return Ok(None);
    }
    if crate::health::paused(&repo.project, "test_keys", line)?.is_some() {
        return settle(0);
    }
    let minutes = cfg.num("gate_timeout_minutes")?.min(LIST_MINUTES);
    let limit = Duration::from_millis(minutes.saturating_mul(crate::worker::minute_ms()));
    let run = crate::gate::run_dir(repo, &format!("{id}-testkeys"))?;
    let ran = proc::split(line)
        .and_then(|w| proc::command(&w, dir))
        .and_then(|mut c| {
            proc::drops::apply(&mut c, &cfg.get("worker_env_drop", ""));
            proc::output_within(c, Some(limit), &run)
        });
    let (names, err): (Vec<String>, String) = match &ran {
        Ok(Some(o)) => (
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect(),
            error_line(&o.stderr, &o.stdout),
        ),
        _ => (Vec::new(), String::new()),
    };
    let failed = match &ran {
        Err(e) => Some(e.message.clone()),
        Ok(None) => Some(format!("it ran longer than {minutes} minutes")),
        Ok(Some(o)) if !o.status.success() => {
            Some(format!("it exited with code {:?}", o.status.code()))
        }
        Ok(_) if names.is_empty() => Some("it printed no test names".to_string()),
        Ok(_) => None,
    };
    if let Some(why) = failed {
        let said = if err.is_empty() { &why } else { &err };
        let ran = crate::health::Ran::Failed(said);
        crate::health::note(&repo.project, "test_keys", line, id, &ran)?;
        let tries = bad["tries"].as_u64().unwrap_or(0) + 1;
        if tries == 1 {
            let data = json!({"why": why, "stderr": err, "tip": tip});
            events::append(repo, Some(id), "test_keys", "failed", data)?;
        }
        return settle(tries);
    }
    crate::health::note(
        &repo.project,
        "test_keys",
        line,
        id,
        &crate::health::Ran::Ok,
    )?;
    kept::store(&c, repo, line, &names)?;
    let (criteria, fixes) = shorten(criteria, &names);
    let bad = unheld(&criteria, &names, "`test_keys` printed");
    if bad.is_empty() {
        repoint(repo, cfg, id, &fixes)?;
        let print = print_of(line, tip, &proof::cited_tests(&criteria));
        db::kv_set(&c, &repo.project, &mark, &print)?;
        return Ok(None);
    }
    send_back(repo, id, line, bad).map(Some)
}

/// The refusal for keys that do not hold, remembered.
fn send_back(repo: &Repo, id: &str, line: &str, bad: Vec<(String, String)>) -> Result<String> {
    let ns: Vec<String> = bad.iter().map(|(n, _)| n.clone()).collect();
    remember(repo, id, &ns)?;
    let texts: Vec<String> = bad.into_iter().map(|(_, t)| t).collect();
    Ok(format!(
        "{}. Copy each name exactly as `{line}` prints it, or cite a whole class",
        texts.join("; ")
    ))
}

/// Stores the names [`shorten`] cut.
fn repoint(
    repo: &Repo,
    cfg: &Config,
    id: &str,
    fixes: &[(String, testkeys::Resolved)],
) -> Result<()> {
    if fixes.is_empty() {
        return Ok(());
    }
    // The builder's claim is still on it: written as that session.
    let ait = crate::ait::Ait::new(repo, cfg)?;
    let show = ait.show(id)?;
    let ait = match show["claim"]["session"].as_str() {
        Some(who) => ait.as_session(who),
        None => ait,
    };
    crate::batch_finish::repoint(&ait, repo, id, fixes)
}

/// The check against the names [`kept`], when the command `line` gave none.
/// Keys that hold are remembered with the failure's `tries`, so nothing is
/// asked again until its next try.
fn stand_in(
    (repo, cfg): (&Repo, &Config),
    id: &str,
    tip: &str,
    criteria: &[Value],
    line: &str,
    tries: u64,
) -> Result<Option<String>> {
    let c = db::open()?;
    let mut criteria = criteria.to_vec();
    if let Some(mut k) = kept::load(&c, repo, line)? {
        let (cut, fixes) = shorten(&criteria, &k.names);
        for key in proof::cited_tests(&cut) {
            // A new test, which older names cannot have.
            if !holds(&key, &k.names)
                && crate::submitkeys::written(repo, tip, crate::submitkeys::name(&key))?
            {
                k.names.push(key);
            }
        }
        let bad = unheld(&cut, &k.names, k.what);
        if !bad.is_empty() {
            return send_back(repo, id, line, bad).map(Some);
        }
        repoint(repo, cfg, id, &fixes)?;
        criteria = cut;
    }
    if tries > 0 {
        let print = print_of(line, tip, &proof::cited_tests(&criteria));
        let v = json!({"print": print, "at": events::now_i64(), "tries": tries});
        db::kv_set(&c, &repo.project, &bad_mark(id), &v.to_string())?;
    }
    Ok(None)
}

/// Names one commit's check of `cited` against `line`.
fn print_of(line: &str, tip: &str, cited: &[String]) -> String {
    crate::sha256::hex(format!("{line}\0{tip}\0{}", cited.join("\0")).as_bytes())
}

fn bad_mark(id: &str) -> String {
    format!("test_keys_bad:{id}")
}

/// What a failed command said: its first line with `error` in it (many
/// tools end with a count), else the last line of its error output.
fn error_line(stderr: &[u8], stdout: &[u8]) -> String {
    let (e, o) = (
        String::from_utf8_lossy(stderr),
        String::from_utf8_lossy(stdout),
    );
    e.lines()
        .chain(o.lines())
        .map(str::trim)
        .find(|l| l.to_lowercase().contains("error"))
        .or_else(|| e.lines().map(str::trim).rfind(|l| !l.is_empty()))
        .unwrap_or("")
        .to_string()
}

/// The most minutes a listing may take (or the gate's limit, if lower): it
/// runs at every submit that cites a test.
const LIST_MINUTES: u64 = 10;
/// How long a failed listing stands before its one more try.
const RETRY_MINUTES: i64 = 15;

/// The criteria that cite a test and that a job's lines leave with none.
pub fn dropped_tests(crit: &[Value], lines: &[(u64, String)]) -> Vec<String> {
    lines
        .iter()
        .filter(|(n, ev)| {
            proof::keys(ev, "test").is_empty()
                && crit.iter().any(|c| {
                    c["n"].as_u64() == Some(*n)
                        && !proof::keys(c["evidence"].as_str().unwrap_or(""), "test").is_empty()
                })
        })
        .map(|(n, _)| n.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<String> {
        [
            "CartTests.AddsTaxes",
            "CartTests.AddsFees",
            "Ns.Area.PriceTests.Works",
            "Totals.Sum(1,\"a.b\")",
        ]
        .map(String::from)
        .to_vec()
    }

    #[test]
    fn only_a_listed_name_a_row_s_test_or_a_whole_class_holds() {
        let n = names();
        // Through the evidence parser, as a criterion cites them.
        let ok = |k: &str| {
            let ev = format!("test:{k}, commit:abc");
            let keys = proof::keys(&ev, "test");
            keys.len() == 1 && holds(keys[0], &n)
        };
        for k in [
            "CartTests.AddsTaxes",
            "CartTests",
            "Ns.Area.PriceTests",
            "Ns.Area.PriceTests.Works",
            "Totals.Sum",
            "Totals",
        ] {
            assert!(ok(k), "{k}");
        }
        for k in [
            // More namespace than the list, a namespace above a class, a
            // name cut off, another case or separator, a bare test name, a
            // fragment of a class, a row that is not there.
            "Ns.Area.CartTests",
            "Ns.Area.CartTests.AddsTaxes",
            "Ns",
            "Ns.Area",
            "CartTests.AddsTax",
            "carttests.addstaxes",
            "CartTests-AddsTaxes",
            "AddsTaxes",
            "CartTe",
            "Area.PriceTests",
            "Totals.Sum(2,\"a.b\")",
            "",
        ] {
            assert!(!ok(k), "{k}");
        }
        assert!(ok("Totals.Sum(1,\"a.b\")"));
        assert!(holds("CartTests.AddsFees(1)", &n), "its rows are left out");
        assert!(!holds("Totals.Sum(1,\"a", &n));
        assert!(holds("Totals.Sum(1,\"a.b\")", &n));
    }

    #[test]
    fn only_more_namespace_before_one_listed_name_is_cut() {
        let mut n = names();
        assert_eq!(cut("Ns.Area.CartTests", &n).as_deref(), Some("CartTests"));
        assert_eq!(
            cut("Ns.CartTests.AddsTaxes", &n).as_deref(),
            Some("CartTests.AddsTaxes")
        );
        assert_eq!(
            cut("Ns.Totals.Sum(1,\"a.b\")", &n).as_deref(),
            Some("Totals.Sum(1,\"a.b\")")
        );
        for k in [
            "CartTests",
            "Ns.CartTests.AddsTax",
            "Other.PriceTests",
            "Ns-CartTests",
        ] {
            assert_eq!(cut(k, &n), None, "{k}");
        }
        // A method that is not there is no class of the same name.
        let doors = ["Door.Shuts", "Opens.Closes"].map(String::from);
        assert_eq!(cut("Shop.Door.Opens", &doors), None);
        assert_eq!(cut("Shop.Opens", &doors).as_deref(), Some("Opens"));
        // Two listed names fit: which one is meant is the builder's to say.
        n.push("Area.CartTests.AddsFees".into());
        assert_eq!(cut("Ns.Area.CartTests", &n), None);
        let crit =
            [json!({"n": 1, "evidence": "test:X.CartTests.AddsFees, commit:abc test:Y.Totals"})];
        let (now, fixes) = shorten(&crit, &names());
        assert_eq!(
            now[0]["evidence"],
            "test:CartTests.AddsFees, commit:abc test:Totals"
        );
        assert_eq!(fixes[0].1.repointed.len(), 2);
    }

    #[test]
    fn a_key_that_does_not_hold_is_named_with_names_like_it() {
        let crit = [
            json!({"n": 1, "evidence": "test:CartTests.AddsTaxes"}),
            json!({"n": 2, "evidence": "test:CartTests.AddsTax, commit:abc"}),
            json!({"n": 3, "evidence": "test:Never.Ran"}),
        ];
        let bad = unheld(&crit, &names(), "listed");
        assert_eq!(bad.len(), 2, "{bad:?}");
        assert_eq!(bad[0].0, "2");
        assert!(
            bad[0]
                .1
                .starts_with("criterion 2: test:CartTests.AddsTax is not a name listed;"),
            "{}",
            bad[0].1
        );
        assert!(bad[1].1.contains("no name is like it"), "{}", bad[1].1);
    }

    #[test]
    fn a_line_that_takes_a_criterion_s_test_away_is_named() {
        let crit = [
            json!({"n": 1, "evidence": "test:CartTests.AddsTax"}),
            json!({"n": 2, "evidence": "commit:abc"}),
            json!({"n": 3, "evidence": "test:A.B"}),
        ];
        let lines = [
            (1, "commit:abc".to_string()),
            (2, "commit:def".to_string()),
            (3, "test:A.C".to_string()),
        ];
        assert_eq!(dropped_tests(&crit, &lines), vec!["1".to_string()]);
    }
}

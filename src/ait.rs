//! ait through its command line with `--json` (aiq never opens its
//! database). The command is, first found: the project's registered ait
//! (`aiq project add --ait`), the config's `ait`, `AIT_EXE`, `ait` on PATH.
//! A relative program path in the registry or the config is from the
//! project's main checkout, and one in `AIT_EXE` from the folder aiq was
//! started in, so it never depends on where a later process runs. ait runs
//! in the main worktree, so it finds the repository's own tracker.

use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use crate::proc;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone)]
pub struct Ait {
    words: Vec<String>,
    dir: PathBuf,
    /// The project whose tracker this is ([`crate::ait_backoff`]).
    project: String,
    /// The session aiq writes as (`<session_prefix>integrator`).
    pub session: String,
    /// A time limit for every call, in place of [`limit_for`]'s.
    limit: Option<Duration>,
}

impl Ait {
    pub fn new(repo: &Repo, cfg: &Config) -> Result<Ait> {
        let prefix = cfg
            .values
            .get("session_prefix")
            .cloned()
            .unwrap_or_else(|| "aiq-".to_string());
        Ok(Ait {
            words: resolve(repo, cfg)?.0,
            dir: repo.root.clone(),
            project: repo.project.clone(),
            session: format!("{prefix}integrator"),
            limit: None,
        })
    }

    /// The same ait, every call of which may take at most `limit`: for
    /// the samples, which are never worth waiting for.
    pub fn within(&self, limit: Duration) -> Ait {
        let mut a = self.clone();
        a.limit = Some(limit);
        a
    }

    /// Which tracker this is: ait's command line and the folder it runs in.
    pub fn tracker(&self) -> String {
        format!("{:?}|{}", self.words, self.dir.display())
    }

    /// The same ait, writing as `session`.
    pub fn as_session(&self, session: &str) -> Ait {
        let mut a = self.clone();
        a.session = session.to_string();
        a
    }

    /// The session this ait writes as.
    pub fn session_name(&self) -> &str {
        &self.session
    }

    /// The ait command line, for a worker's environment.
    pub fn words(&self) -> &[String] {
        &self.words
    }

    /// Runs `ait <args> --json` as `session` and returns its JSON.
    /// Under `aiq serve`, a read is answered from memory while the tracker
    /// has not changed since (see `cache`).
    pub fn call(&self, args: &[&str]) -> Result<Value> {
        // During a scheduling pass, a plain list comes from the pass's one
        // `ait list --all` (crate::ait_snap); a write drops that list.
        if let Some(v) = crate::ait_snap::answer(&self.tracker(), args, || {
            let most = crate::ait_snap::MOST.to_string();
            self.run_for(&["list", "--all", "--limit", &most], Some(routine()))
        }) {
            return v;
        }
        let read = cache::is_read(args);
        if !read {
            crate::ait_snap::written();
            if args.first() != Some(&"version") {
                crate::memo::forget_ait();
            }
        }
        if !cache::on() {
            // Inside a tick's memo scope a read asked again is answered
            // from memory (crate::memo).
            let key = cache::key(self, args);
            if read && let Some(v) = crate::memo::ait_get(&key) {
                return Ok(v);
            }
            let v = self.run(args);
            if read && let Ok(v) = &v {
                crate::memo::ait_put(key, v);
            }
            return v;
        }
        let key = cache::key(self, args);
        if read && let Some(v) = cache::get(self, &key) {
            return Ok(v);
        }
        let head = if read { cache::head(self) } else { None };
        let v = self.run(args);
        match (&v, head) {
            (Ok(v), Some(h)) => cache::put(key, h, v),
            _ if !read && args.first() != Some(&"version") => cache::clear(),
            _ => {}
        }
        v
    }

    /// A read that never comes from `aiq serve`'s memory: for a check
    /// that a write right after depends on.
    pub fn fresh(&self, args: &[&str]) -> Result<Value> {
        self.run(args)
    }

    fn run(&self, args: &[&str]) -> Result<Value> {
        self.run_for(args, self.limit.or_else(|| limit_for(args)))
    }

    fn run_for(&self, args: &[&str], limit: Option<Duration>) -> Result<Value> {
        // A tracker that timed out is not asked again until its wait is over
        // (crate::ait_backoff); only routine calls start or end a wait.
        let routine = limit == Some(routine());
        if args.first() != Some(&"version")
            && let Some(why) = crate::ait_backoff::active(&self.project)
        {
            return Err(crate::ait_backoff::refused(why));
        }
        let started = crate::events::now_i64();
        let v = self.run_once(args, limit);
        if routine {
            match &v {
                Err(e) if e.code == "AIT_TIMEOUT" => {
                    crate::ait_backoff::timed_out(&self.project, started)?
                }
                Ok(_) => crate::ait_backoff::answered(&self.project, started),
                Err(_) => {}
            }
        }
        v
    }

    fn run_once(&self, args: &[&str], limit: Option<Duration>) -> Result<Value> {
        // ait is not "another program" for the memo: its reads are kept.
        let mut c = proc::program(&self.words, &self.dir)?;
        // Texts over ait's limits are fitted, never refused on every tick.
        let fitted = crate::ait_limits::fit_args(args);
        // The session goes in AIT_SESSION, not --as: an ait in remote mode
        // (on a PC that is not ait's host) refuses --as.
        c.args(&fitted)
            .arg("--json")
            .env("AIT_SESSION", &self.session);
        let scratch = crate::home::dir()?.join("tmp");
        let what = args.first().copied().unwrap_or("");
        let t = std::time::Instant::now();
        let out = proc::output_within(c, limit, &scratch);
        crate::steps::spawned("ait", t);
        let out = out.map_err(|e| {
            AiqError::config(format!("could not run ait ({}): {}", self.words.join(" "), e.message))
                .next("aiq project add <repo> --ait <path to ait>, or set `ait = <command>` in tools/aiq/default.cfg")
        })?;
        let Some(out) = out else {
            // It may still have done what it was asked: a caller that
            // retries a write reads the tracker first.
            return Err(AiqError::new(
                "AIT_TIMEOUT",
                format!(
                    "ait {what} did not answer within {} s and was stopped; \
                     what it was asked may or may not have happened",
                    limit.map_or(0, |l| l.as_secs())
                ),
            )
            .retryable());
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let v: Value = serde_json::from_str(text.trim()).unwrap_or(Value::Null);
        if out.status.success() && !v.is_null() {
            return Ok(v);
        }
        let msg = v["error"]["message"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).trim().to_string());
        let code = v["error"]["code"].as_str().unwrap_or("");
        let mut e = AiqError::new("AIT", format!("ait {what} failed: [{code}] {msg}"));
        if v["error"]["retryable"] == true {
            e = e.retryable();
        }
        // `ait check` lists what it found, not an error.
        e.details = Some(if v["problems"].is_array() {
            v
        } else {
            v["error"].clone()
        });
        Err(e)
    }

    /// The issues `ait check --git` names now (its exit 7 is an answer,
    /// not a failure): asked afresh, never from a cache, within 300 s (not
    /// a routine call: a slow check never backs the tracker off).
    pub fn check_git(&self) -> Result<Vec<String>> {
        let v = match self
            .within(Duration::from_secs(300))
            .fresh(&["check", "--git"])
        {
            Ok(v) => v,
            Err(e) => match e.details.as_ref().filter(|d| d["problems"].is_array()) {
                Some(d) => d.clone(),
                None => return Err(e),
            },
        };
        let mut ids: Vec<String> = Vec::new();
        for p in v["problems"].as_array().into_iter().flatten() {
            if let Some(id) = p["issue"].as_str().filter(|i| !i.is_empty())
                && !ids.iter().any(|x| x == id)
            {
                ids.push(id.to_string());
            }
        }
        Ok(ids)
    }

    pub fn show(&self, id: &str) -> Result<Value> {
        self.call(&["show", id, "--notes", "1000"])
    }

    /// Issues in review, in ait's order.
    pub fn in_review(&self) -> Result<Vec<Value>> {
        let v = self.call(&["list", "--state", "in_review", "--limit", "1000"])?;
        Ok(v["issues"].as_array().cloned().unwrap_or_default())
    }

    /// The review children of `id`, dropped ones left out.
    pub fn reviews(&self, id: &str) -> Result<Vec<Value>> {
        let v = self.call(&["list", "--parent", id, "--type", "review", "--all"])?;
        Ok(v["issues"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|i| i["state"] != "dropped")
            .collect())
    }

    /// The session whose `done` closed `rev` last.
    pub fn closed_by(&self, rev: &str) -> Result<Option<String>> {
        let v = self.call(&["activity", "--issue", rev, "--limit", "500"])?;
        Ok(v["events"]
            .as_array()
            .into_iter()
            .flatten()
            .rfind(|e| e["action"] == "done")
            .and_then(|e| e["session"].as_str().map(str::to_string)))
    }

    pub fn note(&self, id: &str, text: &str) -> Result<()> {
        self.call(&["note", id, text]).map(|_| ())
    }

    pub fn state(&self, id: &str, state: &str, reason: &str) -> Result<()> {
        self.call(&["state", id, state, "--reason", reason])
            .map(|_| ())
    }

    pub fn done(&self, id: &str, summary: &str) -> Result<()> {
        self.call(&["done", id, "--summary", summary]).map(|_| ())
    }
}

impl Ait {
    pub fn list(&self, state: &str) -> Result<Vec<Value>> {
        let v = self.call(&["list", "--state", state, "--limit", "1000"])?;
        Ok(v["issues"].as_array().cloned().unwrap_or_default())
    }

    /// What `ait next` would offer for `prefix` (or any prefix), in order.
    pub fn next(&self, prefix: Option<&str>) -> Result<Vec<Value>> {
        // Past the first 20: issues that wait (tooling work, say) must not
        // hide the ready work behind them.
        let mut args = vec!["next", "--limit", "100"];
        if let Some(p) = prefix {
            args.extend(["--prefix", p]);
        }
        let v = self.call(&args)?;
        Ok(v["issues"].as_array().cloned().unwrap_or_default())
    }

    /// Claims `id` for this session (again, if it holds it already).
    pub fn claim(&self, id: &str, lease_hours: u64) -> Result<Value> {
        let lease = format!("{}h", lease_hours.max(1));
        self.call(&["claim", id, "--lease", &lease])
    }
}

/// ait refused a claim at a WIP limit (`WIP_LIMIT`): the work waits for a
/// free claim, nothing failed.
/// Files a child of `parent` (`ait add <prefix> <title> --parent <parent>`
/// plus `more`). ait numbers a child in its parent's group; when that group
/// has no free number left, an ait with `group-auto` places the child
/// itself, and on an older one aiq tries once more in the prefix's newest
/// group with room (a new one when that is full too).
pub fn add_child(ait: &Ait, parent: &str, title: &str, more: &[&str]) -> Result<Value> {
    let prefix = parent.split('-').next().unwrap_or(parent);
    let auto = crate::overview::has(ait, "group-auto");
    let add = |spec: &str| {
        let mut a = vec!["add", spec, title, "--parent", parent];
        a.extend_from_slice(more);
        if auto {
            a.extend(["--group", "auto"]);
        }
        ait.call(&a)
    };
    match add(prefix) {
        Err(e)
            if e.details
                .as_ref()
                .is_some_and(|d| d["code"] == "GROUP_FULL") =>
        {
            let v = ait.call(&["list", "--prefix", prefix, "--all", "--limit", "100000"])?;
            let ids: Vec<&str> = v["issues"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|i| i["id"].as_str())
                .collect();
            add(&format!("{prefix}-{}", group_with_room(&ids)))
        }
        r => r,
    }
}

/// The newest id group (`PREFIX-<group>-NN`) among `ids` with a free
/// number, or the one after it when it is full.
pub fn group_with_room(ids: &[&str]) -> u32 {
    let mut used: std::collections::BTreeMap<u32, u32> = std::collections::BTreeMap::new();
    for i in ids {
        let mut parts = i.split('-').skip(1);
        if let (Some(Ok(g)), Some(Ok(n))) = (
            parts.next().map(str::parse::<u32>),
            parts.next().map(str::parse::<u32>),
        ) {
            let e = used.entry(g).or_insert(0);
            *e = (*e).max(n);
        }
    }
    match used.iter().next_back() {
        None => 1,
        Some((g, n)) if *n < 99 => *g,
        Some((g, _)) => g + 1,
    }
}

pub fn is_wip_limit(e: &AiqError) -> bool {
    e.code == "AIT" && e.message.contains("[WIP_LIMIT]")
}

/// Where the ait command comes from, for `aiq project list` and errors.
pub const SOURCES: [&str; 5] = ["registry", "config", "AIT_EXE", "bundled", "PATH"];

/// The ait command line, each relative program path made absolute, and
/// where it came from (one of [`SOURCES`]): the registry's pin (a path, or
/// `bundled` for the ait aiq ships), the config's `ait`, `AIT_EXE`, the ait
/// aiq ships ([`crate::ait_pin`]), `ait` on PATH. The ait aiq ships is used
/// only once the project's tracker is backed up for it.
pub fn resolve(repo: &Repo, cfg: &Config) -> Result<(Vec<String>, &'static str)> {
    let absolute = |mut words: Vec<String>, base: &Path| {
        if let Some(first) = words.first_mut() {
            let p = PathBuf::from(&*first);
            if p.is_relative() && (first.contains('/') || first.contains('\\')) {
                *first = base.join(p).to_string_lossy().to_string();
            }
        }
        words
    };
    let pinned = repo.ait.as_deref() == Some(Path::new("bundled"));
    if let Some(a) = repo.ait.as_ref().filter(|_| !pinned) {
        let w = vec![a.to_string_lossy().to_string()];
        return Ok((absolute(w, &repo.root), SOURCES[0]));
    }
    let own = if let Some(line) = cfg.values.get("ait").filter(|_| !pinned) {
        Some((absolute(proc::split(line)?, &repo.root), SOURCES[1]))
    } else if let Some(v) = std::env::var("AIT_EXE")
        .ok()
        .filter(|v| !v.trim().is_empty() && !pinned)
    {
        // AIT_EXE names one program; spaces are part of its path.
        Some((absolute(vec![v], &std::env::current_dir()?), SOURCES[2]))
    } else {
        None
    };
    if let Some(o) = own {
        return Ok(o);
    }
    let before = vec!["ait".to_string()];
    if let Some(p) = crate::ait_pin::exe()
        && crate::ait_pin::switch_ok(repo, &p, &before)?
    {
        let from = if pinned { SOURCES[0] } else { SOURCES[3] };
        return Ok((vec![p.to_string_lossy().to_string()], from));
    }
    Ok((before, SOURCES[4]))
}

/// The ait program for the gate's `AIT_EXE`: the project's ait (see
/// [`resolve`]) when it names one program file. The gate then asks the same
/// ait as aiq, with the config beside it, whatever `AIT_EXE` the shell that
/// started `aiq run` had. `None` when it is `ait` on PATH or a longer
/// command line (the environment is kept).
pub fn program(repo: &Repo, cfg: &Config) -> Option<PathBuf> {
    let (words, _) = resolve(repo, cfg).ok()?;
    let [one] = words.as_slice() else {
        return None;
    };
    let p = PathBuf::from(one);
    p.is_file().then_some(p)
}

/// How long aiq waits for a routine ait call (claims, notes, state,
/// show, list, next): ait answers these in well under a second, so one
/// that takes this long is stuck, and stopping it keeps a tick from
/// hanging behind it (120 s; see [`crate::ait_backoff::routine`]).
pub use crate::ait_backoff::routine;

/// How long one ait call may take: maintenance (`backup`, `check`, and a
/// list of every issue) as long as it takes, everything else [`routine`].
pub fn limit_for(args: &[&str]) -> Option<Duration> {
    match args.first() {
        Some(&("backup" | "check")) => None,
        _ if args.contains(&"--all") => None,
        _ => Some(routine()),
    }
}

pub fn finished(issue: &Value) -> bool {
    issue["state"] == "done" || issue["state"] == "released"
}

/// The dashboard's memory of ait's answers. Each answer is kept with the
/// tracker's newest event (`ait activity --limit 1` gives its `head`, asked
/// at most once a second): while the head is the same, nothing in the
/// tracker changed and the answer is reused, for up to 30 s (claim leases
/// age with the clock). A write through aiq forgets everything. Only
/// `aiq serve` turns it on; ticks and commands always ask ait.
mod cache {
    use super::Ait;
    use serde_json::Value;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    static ON: AtomicBool = AtomicBool::new(false);
    type Entries = HashMap<String, (i64, Instant, Value)>;
    type Heads = HashMap<String, (Instant, i64)>;
    static MEM: OnceLock<Mutex<(Entries, Heads)>> = OnceLock::new();
    const KEEP: Duration = Duration::from_secs(30);
    const HEAD_AGE: Duration = Duration::from_secs(1);

    pub fn enable() {
        ON.store(true, Ordering::Relaxed);
    }

    pub fn on() -> bool {
        ON.load(Ordering::Relaxed)
    }

    fn mem() -> &'static Mutex<(Entries, Heads)> {
        MEM.get_or_init(|| Mutex::new((HashMap::new(), HashMap::new())))
    }

    /// Calls that only read (`version` is the link card's live probe).
    pub fn is_read(args: &[&str]) -> bool {
        matches!(
            args.first(),
            Some(&("show" | "list" | "activity" | "overview"))
        ) || (args.first() == Some(&"next") && !args.contains(&"--claim"))
    }

    fn tracker(a: &Ait) -> String {
        format!("{:?}|{}", a.words, a.dir.display())
    }

    pub fn key(a: &Ait, args: &[&str]) -> String {
        format!("{:?}|{}|{}|{args:?}", a.words, a.dir.display(), a.session)
    }

    /// The tracker's newest event, asked at most once a second. An ait
    /// with `overview` answers `overview --if-head <last>`: a few bytes
    /// while nothing changed, else the new overview, kept at once.
    pub fn head(a: &Ait) -> Option<i64> {
        let t = tracker(a);
        let mut last = None;
        if let Ok(m) = mem().lock()
            && let Some((at, h)) = m.1.get(&t)
        {
            if at.elapsed() < HEAD_AGE {
                return Some(*h);
            }
            last = Some(*h);
        }
        let h = if crate::overview::has(a, "overview") {
            let base = crate::overview::args();
            let mut args = base.clone();
            let since = last.map(|h| h.to_string());
            if let Some(s) = &since {
                args.extend(["--if-head", s.as_str()]);
            }
            let v = a.run(&args).ok()?;
            let h = v["head"].as_i64()?;
            if v["unchanged"] != true {
                put(key(a, &base), h, &v);
            }
            h
        } else {
            a.run(&["activity", "--limit", "1"]).ok()?["head"].as_i64()?
        };
        if let Ok(mut m) = mem().lock() {
            m.1.insert(t, (Instant::now(), h));
        }
        Some(h)
    }

    pub fn get(a: &Ait, key: &str) -> Option<Value> {
        let h = head(a)?;
        let m = mem().lock().ok()?;
        let (eh, at, v) = m.0.get(key)?;
        (*eh == h && at.elapsed() < KEEP).then(|| v.clone())
    }

    pub fn put(key: String, head: i64, v: &Value) {
        if let Ok(mut m) = mem().lock() {
            m.0.retain(|_, (_, at, _)| at.elapsed() < KEEP);
            m.0.insert(key, (head, Instant::now(), v.clone()));
        }
    }

    pub fn clear() {
        if let Ok(mut m) = mem().lock() {
            m.0.clear();
            m.1.clear();
        }
    }
}

/// Lets `aiq serve` reuse ait's answers while the tracker is unchanged.
pub fn enable_cache() {
    cache::enable();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_group_sends_the_child_to_the_newest_group_with_room() {
        let full: Vec<String> = (0..100).map(|n| format!("OPS-100-{n:02}")).collect();
        let mut ids: Vec<&str> = full.iter().map(String::as_str).collect();
        ids.extend(["OPS-008-01", "OPS-009-01"]);
        assert_eq!(group_with_room(&ids), 101);
        ids.push("OPS-101-00");
        assert_eq!(group_with_room(&ids), 101);
        assert_eq!(group_with_room(&["OPS-003-07"]), 3);
        assert_eq!(group_with_room(&[]), 1);
    }
}

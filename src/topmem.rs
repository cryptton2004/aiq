//! Who used the memory at a peak. When a machine sample reads memory at or
//! above [`PEAK`] percent, the sampler also records the processes using
//! the most memory, grouped by name (no command lines: they can carry
//! paths and secrets), at most once per [`EVERY_MS`] and only within the
//! sample's time budget. Each peak then has a named cause instead of a
//! guess (2026-12-14: the gate, two SQL containers, a browser and 38 build
//! servers left behind were found by hand). Shown on the Machines page.
//! Beside them it keeps the largest program that is not aiq's own
//! ([`outside`]), which a red at the peak then names.

use crate::probe::Proc;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

/// Memory in use (%) from which a sample names the biggest users.
pub const PEAK: f64 = 90.0;
/// At most one snapshot in this long (ms).
pub const EVERY_MS: i64 = 10 * 60_000;
/// How many names a snapshot keeps.
const KEEP: usize = 15;

/// The biggest memory users now, by name: `[{name, count, mb}]`, biggest
/// first, and the largest [`outside`] aiq and its `jobs` (process ids);
/// empty when they cannot be read by `deadline`.
pub fn snapshot(deadline: std::time::Instant, jobs: &[u32]) -> (Vec<Value>, Option<Value>) {
    if !cfg!(windows) {
        return (group(linux()), None);
    }
    let procs =
        crate::probe::processes_by(crate::probe::Need::Memory, deadline).unwrap_or_default();
    let pairs = procs.iter().filter_map(|p| Some((image(p), p.mb?)));
    (group(pairs.collect()), outside(&procs, jobs))
}

/// The image name without `.exe`, as the names were always shown.
fn image(p: &Proc) -> String {
    p.name.strip_suffix(".exe").unwrap_or(&p.name).to_string()
}

/// The largest program, by name, that neither is aiq nor was started below
/// aiq or one of its `jobs`. A parent counts only when it started before
/// its child: else its id was used again. `None` when parents or start
/// times cannot be read, since anything could then be aiq's.
pub fn outside(procs: &[Proc], jobs: &[u32]) -> Option<Value> {
    if !procs
        .iter()
        .any(|p| p.parent.is_some() && p.started.is_some())
    {
        return None;
    }
    let by: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let ours = |p: &Proc| {
        let mut at = p;
        // A chain is short; the bound ends one that loops.
        for _ in 0..64 {
            if image(at).eq_ignore_ascii_case("aiq") || jobs.contains(&at.pid) {
                return true;
            }
            let Some(up) = at.parent.and_then(|id| by.get(&id)) else {
                return false;
            };
            if up.started > at.started {
                return false;
            }
            at = up;
        }
        false
    };
    let rest = procs
        .iter()
        .filter(|p| !SYSTEM.contains(&image(p).as_str()) && !ours(p))
        .filter_map(|p| Some((image(p), p.mb?)));
    group(rest.collect()).into_iter().next()
}

/// Windows' own bookkeeping, which is no program anyone could close.
const SYSTEM: &[&str] = &["Idle", "System", "Registry", "Memory Compression"];

fn linux() -> Vec<(String, f64)> {
    let Ok(dirs) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    dirs.flatten()
        .filter(|d| {
            d.file_name()
                .to_string_lossy()
                .chars()
                .all(|c| c.is_ascii_digit())
        })
        .filter_map(|d| std::fs::read_to_string(d.path().join("status")).ok())
        .filter_map(|s| {
            let get = |k: &str| s.lines().find_map(|l| l.strip_prefix(k)).map(str::trim);
            let name = get("Name:")?.to_string();
            let kb: f64 = get("VmRSS:")?.split_whitespace().next()?.parse().ok()?;
            Some((name, kb / 1024.0))
        })
        .collect()
}

/// Groups by name and keeps the biggest [`KEEP`].
pub fn group(pairs: Vec<(String, f64)>) -> Vec<Value> {
    let mut by: BTreeMap<String, (u64, f64)> = BTreeMap::new();
    for (n, mb) in pairs {
        let e = by.entry(n).or_default();
        e.0 += 1;
        e.1 += mb;
    }
    let mut v: Vec<(String, (u64, f64))> = by.into_iter().collect();
    v.sort_by(|a, b| b.1.1.total_cmp(&a.1.1).then(a.0.cmp(&b.0)));
    v.into_iter()
        .take(KEEP)
        .map(|(name, (count, mb))| json!({"name": name, "count": count, "mb": mb.round()}))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peak_names_its_biggest_users_by_name() {
        let pairs = [
            ("MSBuild", 50.0),
            ("MSBuild", 50.0),
            ("chrome", 200.0),
            ("Idle", 0.0),
        ];
        let top = group(pairs.iter().map(|(n, m)| (n.to_string(), *m)).collect());
        assert_eq!(top[0], json!({"name": "chrome", "count": 1, "mb": 200.0}));
        assert_eq!(top[1], json!({"name": "MSBuild", "count": 2, "mb": 100.0}));
        assert_eq!(top.len(), 3);
        let many: Vec<(String, f64)> = (0..30).map(|i| (format!("p{i}"), f64::from(i))).collect();
        assert_eq!(group(many).len(), 15);
    }

    #[test]
    fn the_largest_program_outside_aiqs_jobs_is_named() {
        let p = |pid, parent, name: &str, started, mb| Proc {
            pid,
            parent: Some(parent),
            name: name.to_string(),
            cpu_ms: None,
            started: Some(started),
            mb: Some(mb),
        };
        let mut procs = vec![
            p(1, 0, "aiq.exe", 10, 50.0),
            p(2, 1, "dotnet.exe", 20, 9_000.0),
            p(3, 2, "testhost.exe", 30, 8_000.0),
            p(4, 0, "cmd.exe", 10, 5.0),
            p(5, 4, "node.exe", 20, 7_000.0),
            p(6, 0, "llama-server.exe", 5, 6_000.0),
            p(7, 0, "Memory Compression", 1, 9_500.0),
        ];
        // The job runs as process 4: what it started is aiq's too.
        let top = outside(&procs, &[4]).unwrap();
        assert_eq!(
            top,
            json!({"name": "llama-server", "count": 1, "mb": 6000.0})
        );
        // An older process whose parent's id was used again is not a child.
        procs.push(p(8, 2, "chrome.exe", 3, 6_500.0));
        assert_eq!(outside(&procs, &[4]).unwrap()["name"], "chrome");
        for p in &mut procs {
            p.parent = None;
        }
        assert_eq!(outside(&procs, &[4]), None);
    }
}

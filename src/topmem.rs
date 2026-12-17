//! Who used the memory at a peak. When a machine sample reads memory at or
//! above [`PEAK`] percent, the sampler also records the processes using
//! the most memory, grouped by name (no command lines: they can carry
//! paths and secrets), at most once per [`EVERY_MS`] and only within the
//! sample's time budget. Each peak then has a named cause instead of a
//! guess (2026-12-14: the gate, two SQL containers, a browser and 38 build
//! servers left behind were found by hand). Shown on the Machines page.

use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Memory in use (%) from which a sample names the biggest users.
pub const PEAK: f64 = 90.0;
/// At most one snapshot in this long (ms).
pub const EVERY_MS: i64 = 10 * 60_000;
/// How many names a snapshot keeps.
const KEEP: usize = 15;

/// The biggest memory users now, by name: `[{name, count, mb}]`, biggest
/// first; empty when they cannot be read by `deadline`.
pub fn snapshot(deadline: std::time::Instant) -> Vec<Value> {
    let pairs = if cfg!(windows) {
        windows(deadline)
    } else {
        linux()
    };
    group(pairs)
}

/// By image name without `.exe`, as the names were always shown.
fn windows(deadline: std::time::Instant) -> Vec<(String, f64)> {
    crate::probe::processes_by(crate::probe::Need::Memory, deadline)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| {
            let name = p.name.strip_suffix(".exe").unwrap_or(&p.name).to_string();
            Some((name, p.mb?))
        })
        .collect()
}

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
}

//! Whether a worker's process still runs, the one way every collector
//! asks it. On Windows one process list per moment (read inside aiq) answers every
//! job; a list that cannot be read answers "unknown", never "gone".

use crate::error::Result;
use crate::faults::Seen;
use serde_json::Value;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long one process list answers every job's question.
const FRESH: Duration = Duration::from_secs(2);

/// `(when read, (pid, image name in lower case))`.
type Snapshot = (Instant, Vec<(u32, String)>);
static LAST: Mutex<Option<Snapshot>> = Mutex::new(None);

/// What a running job's process shows now: alive, missed once (looked at
/// again next time) or gone ([`crate::faults::look`]). A job with no pid
/// yet is alive for its first minute. One whose worker is gone while its
/// engine still runs, here or on an agent, is not gone yet: nothing may
/// start in its checkout.
pub fn look(
    job: i64,
    pid: Option<u32>,
    token: &str,
    program: &str,
    started: i64,
    data: &Value,
) -> Result<Seen> {
    let alive = match pid {
        Some(p) => seems_ours(p, token, program),
        None => crate::events::now_i64() - started < 60_000,
    };
    let seen = crate::faults::look(job, alive, data)?;
    if seen != Seen::Gone {
        return Ok(seen);
    }
    let dir = std::path::Path::new(data["dir"].as_str().unwrap_or(""));
    let left = crate::lease::busy(dir)?.is_some() || crate::relay::still_runs(data)?;
    Ok(if left { Seen::Checking } else { Seen::Gone })
}

/// Whether `pid` looks like the job's process. When the OS cannot say,
/// it does: a missed answer never counts toward "gone".
pub fn seems_ours(pid: u32, token: &str, program: &str) -> bool {
    if !cfg!(windows) {
        return crate::jobs::is_ours(pid, token, program);
    }
    match list(true) {
        Some(procs) => image_matches(&procs, pid, program),
        None => true,
    }
}

/// Whether the list shows `pid` running `program`'s image.
pub fn image_matches(procs: &[(u32, String)], pid: u32, program: &str) -> bool {
    let image = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_lowercase();
    let image = image.trim_end_matches(".exe");
    !image.is_empty()
        && procs
            .iter()
            .any(|(p, name)| *p == pid && name.trim_end_matches(".exe") == image)
}

/// Every process now as `(pid, image name in lower case)`, or `None`
/// when it could not be read. `cached`: a list under [`FRESH`] old will do.
pub fn list(cached: bool) -> Option<Vec<(u32, String)>> {
    if cached
        && let Ok(l) = LAST.lock()
        && let Some((at, procs)) = l.as_ref()
        && at.elapsed() < FRESH
    {
        return Some(procs.clone());
    }
    let procs: Vec<(u32, String)> = crate::probe::processes(crate::probe::Need::Names)?
        .into_iter()
        .map(|p| (p.pid, p.name.to_lowercase()))
        .collect();
    if let Ok(mut l) = LAST.lock() {
        *l = Some((Instant::now(), procs.clone()));
    }
    Some(procs)
}

/// Like [`crate::jobs::is_ours`], but on Windows any live process with that pid counts
/// (the image name check can miss, and a wrong "yes" here only makes an
/// update wait).
pub fn may_be_ours(pid: u32, token: &str, program: &str) -> bool {
    if !cfg!(windows) {
        return crate::jobs::is_ours(pid, token, program);
    }
    // Bounded; an unreadable list counts as running, so an update waits.
    list(true).is_none_or(|procs| procs.iter().any(|(p, _)| *p == pid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_list_names_each_pid_and_image() {
        let procs = vec![
            (0, "system idle process".to_string()),
            (4242, "claude.exe".to_string()),
        ];
        assert!(image_matches(&procs, 4242, r"C:\bin\Claude.EXE"));
        assert!(image_matches(&procs, 4242, "claude"));
        assert!(!image_matches(&procs, 4242, "codex.exe"));
        assert!(!image_matches(&procs, 4243, "claude.exe"));
        assert!(!image_matches(&procs, 4242, ""));
    }
}

//! Whether a worker's process still runs, the one way every collector
//! asks it. On Windows one bounded process list per moment answers every
//! job; a list that cannot be read answers "unknown", never "gone".

use crate::error::Result;
use crate::faults::Seen;
use serde_json::Value;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long one process list answers every job's question.
const FRESH: Duration = Duration::from_secs(2);
/// The longest a process list may take.
const LIMIT: Duration = Duration::from_secs(15);

/// `(when read, (pid, image name in lower case))`.
type Snapshot = (Instant, Vec<(u32, String)>);
static LAST: Mutex<Option<Snapshot>> = Mutex::new(None);

/// What a running job's process shows now: alive, missed once (looked at
/// again next time) or gone ([`crate::faults::look`]). A job with no pid
/// yet is alive for its first minute.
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
    crate::faults::look(job, alive, data)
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

/// Every process now (Windows `tasklist`), or `None` when it could not be
/// read within [`LIMIT`]. `cached`: a list under [`FRESH`] old will do.
/// No lock is held while the list is read.
pub fn list(cached: bool) -> Option<Vec<(u32, String)>> {
    if cached
        && let Ok(l) = LAST.lock()
        && let Some((at, procs)) = l.as_ref()
        && at.elapsed() < FRESH
    {
        return Some(procs.clone());
    }
    let mut c = std::process::Command::new("tasklist");
    c.args(["/FO", "CSV", "/NH"]);
    let scratch = crate::home::dir().ok()?.join("tmp");
    let t = Instant::now();
    let out = crate::proc::output_within(c, Some(LIMIT), &scratch);
    crate::steps::spawned("tasklist", t);
    let out = out.ok().flatten()?;
    if !out.status.success() {
        return None;
    }
    let procs = parse(&String::from_utf8_lossy(&out.stdout));
    if procs.is_empty() {
        return None;
    }
    if let Ok(mut l) = LAST.lock() {
        *l = Some((Instant::now(), procs.clone()));
    }
    Some(procs)
}

/// `"image.exe","1234",...` lines as `(pid, image in lower case)`.
pub fn parse(text: &str) -> Vec<(u32, String)> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.trim().split("\",\"");
            let image = f.next()?.trim_start_matches('"').to_lowercase();
            let pid = f.next()?.trim_end_matches('"').parse::<u32>().ok()?;
            Some((pid, image))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_list_names_each_pid_and_image() {
        let text = "\"System Idle Process\",\"0\",\"Services\",\"0\",\"8 K\"\r\n\
                    \"claude.exe\",\"4242\",\"Console\",\"1\",\"212,004 K\"\r\n\
                    garbage\r\n";
        let procs = parse(text);
        assert_eq!(procs.len(), 2);
        assert!(image_matches(&procs, 4242, r"C:\bin\Claude.EXE"));
        assert!(image_matches(&procs, 4242, "claude"));
        assert!(!image_matches(&procs, 4242, "codex.exe"));
        assert!(!image_matches(&procs, 4243, "claude.exe"));
        assert!(!image_matches(&procs, 4242, ""));
    }
}

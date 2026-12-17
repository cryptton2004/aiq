//! Machine readings taken inside aiq, never by starting a helper program
//! (Windows: `crate::win`). Each read runs on its own thread with a
//! deadline, at most [`MAX_READS`] at once, so a call stuck in the OS
//! never stalls a tick, a sample or a gate's timeout. A read that fails,
//! times out or is implausible is unknown (`None`), never a zero.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// Reads running now: stuck ones never pile up threads.
#[cfg_attr(not(windows), allow(dead_code))]
static READS: AtomicUsize = AtomicUsize::new(0);
#[cfg_attr(not(windows), allow(dead_code))]
const MAX_READS: usize = 3;

/// Runs `f` on its own thread and waits at most `limit` for it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn bounded<T: Send + 'static>(
    limit: Duration,
    f: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    if READS.fetch_add(1, Ordering::AcqRel) >= MAX_READS {
        READS.fetch_sub(1, Ordering::AcqRel);
        return None;
    }
    let (tx, rx) = mpsc::channel();
    let started = std::thread::Builder::new()
        .name("aiq-probe".into())
        .spawn(move || {
            let out = f();
            READS.fetch_sub(1, Ordering::AcqRel);
            let _ = tx.send(out);
        });
    if started.is_err() {
        READS.fetch_sub(1, Ordering::AcqRel);
        return None;
    }
    rx.recv_timeout(limit).ok().flatten()
}

/// What a process read fills in besides pid, parent and name.
#[derive(Clone, Copy)]
pub enum Need {
    /// Liveness: names only.
    Names,
    /// The gate hang check: CPU time and start time.
    Cpu,
    /// Top memory users: private bytes.
    Memory,
}

/// One running process.
#[derive(Debug, Clone)]
pub struct Proc {
    pub pid: u32,
    pub parent: Option<u32>,
    /// The image name as the OS gives it (`Claude.exe`).
    pub name: String,
    /// CPU time used so far (ms); `None` when it could not be read.
    pub cpu_ms: Option<u64>,
    /// When it started, in the OS's own ticks; `None` when unread.
    pub started: Option<u64>,
    /// Private memory in MB; `None` when it could not be read.
    pub mb: Option<f64>,
}

/// Every process now (Windows), or `None` when the list cannot be read
/// in time or does not show aiq itself.
pub fn processes(need: Need) -> Option<Vec<Proc>> {
    #[cfg(windows)]
    {
        let me = std::process::id();
        bounded(Duration::from_secs(15), move || {
            crate::win::processes(need)
                .ok()
                .filter(|l| l.iter().any(|p| p.pid == me))
        })
    }
    #[cfg(not(windows))]
    {
        let _ = need;
        None
    }
}

/// The CPU time (ms) of `root` and every process below it; `None` when
/// `root` is not listed or any of them could not be read, so an unreadable
/// process never makes a busy tree look still. A "child" that started
/// before its parent is another process that reused a pid, not a child.
pub fn tree_cpu(procs: &[Proc], root: u32) -> Option<u64> {
    let first = procs.iter().find(|p| p.pid == root)?;
    let mut sum = first.cpu_ms?;
    let mut todo = vec![first];
    let mut seen = vec![root];
    while let Some(parent) = todo.pop() {
        for p in procs.iter().filter(|p| p.parent == Some(parent.pid)) {
            if seen.contains(&p.pid) {
                continue;
            }
            if let (Some(a), Some(b)) = (p.started, parent.started)
                && a < b
            {
                continue;
            }
            seen.push(p.pid);
            todo.push(p);
            sum += p.cpu_ms?;
        }
    }
    Some(sum)
}

/// CPU in use (%) between two `(idle, kernel, user)` readings, where
/// kernel time includes idle time; `None` when no time passed or the
/// counters went backwards.
pub fn cpu_between(a: (u64, u64, u64), b: (u64, u64, u64)) -> Option<f64> {
    let idle = b.0.checked_sub(a.0)?;
    let total = b.1.checked_sub(a.1)?.checked_add(b.2.checked_sub(a.2)?)?;
    if total == 0 || idle > total {
        return None;
    }
    Some(((1.0 - idle as f64 / total as f64) * 100.0).round())
}

/// The sampler's CPU reading: the first one, and the first after a failed
/// read, only set a baseline (`None`), so an unprimed or failed reading
/// never shows as a number. `last` is the sampler's own state.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn cpu_step(last: &mut Option<(u64, u64, u64)>, now: Option<(u64, u64, u64)>) -> Option<f64> {
    let Some(now) = now else {
        *last = None;
        return None;
    };
    let was = last.replace(now)?;
    cpu_between(was, now)
}

/// Minutes between two FILETIME readings of the same instant, UTC then
/// local: the UTC offset.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn offset_minutes(utc: u64, local: u64) -> i64 {
    (local as i128 - utc as i128).div_euclid(600_000_000) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, parent: u32, cpu: Option<u64>, started: u64) -> Proc {
        Proc {
            pid,
            parent: Some(parent),
            name: format!("p{pid}"),
            cpu_ms: cpu,
            started: Some(started),
            mb: None,
        }
    }

    #[test]
    fn a_tree_with_an_unreadable_process_has_no_cpu_figure() {
        let procs = vec![
            p(10, 1, Some(5), 100),
            p(11, 10, Some(7), 110),
            p(12, 11, Some(1), 120),
            p(20, 1, None, 100),
        ];
        assert_eq!(tree_cpu(&procs, 10), Some(13));
        assert_eq!(tree_cpu(&procs, 99), None);
        let mut hidden = procs.clone();
        hidden[2].cpu_ms = None;
        assert_eq!(tree_cpu(&hidden, 10), None);
        // An unreadable process outside the tree changes nothing.
        assert_eq!(tree_cpu(&procs, 11), Some(8));
        // A process older than its "parent" reused a pid: not counted.
        let mut reused = procs.clone();
        reused.push(p(30, 12, Some(50), 50));
        assert_eq!(tree_cpu(&reused, 10), Some(13));
    }

    #[test]
    fn cpu_is_a_share_of_the_interval_and_unknown_until_primed() {
        assert_eq!(cpu_between((0, 0, 0), (50, 100, 100)), Some(75.0));
        assert_eq!(cpu_between((0, 0, 0), (100, 100, 0)), Some(0.0));
        assert_eq!(cpu_between((0, 0, 0), (0, 100, 100)), Some(100.0));
        assert_eq!(cpu_between((5, 5, 5), (5, 5, 5)), None);
        assert_eq!(cpu_between((9, 9, 9), (1, 1, 1)), None);
        let mut last = None;
        assert_eq!(cpu_step(&mut last, Some((0, 0, 0))), None);
        assert_eq!(cpu_step(&mut last, Some((50, 100, 100))), Some(75.0));
        // A failed read is unknown and the next one starts again.
        assert_eq!(cpu_step(&mut last, None), None);
        assert_eq!(cpu_step(&mut last, Some((60, 120, 120))), None);
        assert_eq!(cpu_step(&mut last, Some((60, 220, 120))), Some(100.0));
    }

    #[test]
    fn the_offset_is_whole_minutes_either_side_of_utc() {
        let min = 600_000_000u64;
        let t = 133_000_000_000_000_000u64;
        assert_eq!(offset_minutes(t, t + 120 * min), 120);
        assert_eq!(offset_minutes(t, t - 210 * min), -210);
        assert_eq!(offset_minutes(t, t + 345 * min), 345);
        assert_eq!(offset_minutes(t, t), 0);
    }

    #[test]
    fn a_stuck_read_is_unknown_in_time() {
        let t = std::time::Instant::now();
        let r: Option<u8> = bounded(Duration::from_millis(100), || {
            std::thread::sleep(Duration::from_millis(400));
            Some(1)
        });
        assert_eq!(r, None);
        assert!(t.elapsed() < Duration::from_millis(350));
        assert_eq!(bounded(Duration::from_secs(5), || Some(2)), Some(2));
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_read_lists_this_process_with_its_counters() {
        let me = std::process::id();
        let cpu = processes(Need::Cpu).unwrap_or_default();
        let Some(mine) = cpu.iter().find(|p| p.pid == me) else {
            panic!("own pid {me} not listed");
        };
        assert!(mine.parent.is_some() && !mine.name.is_empty());
        assert!(mine.cpu_ms.is_some() && mine.started.is_some());
        let mem = processes(Need::Memory).unwrap_or_default();
        let Some(mine) = mem.iter().find(|p| p.pid == me) else {
            panic!("own pid {me} not listed");
        };
        assert!(mine.mb.is_some_and(|m| m > 0.0));
        let off = crate::win::utc_offset_minutes().unwrap_or(9_999);
        assert!(off.abs() <= 14 * 60, "{off}");
        assert!(crate::win::disk_free(std::path::Path::new(".")).is_ok());
        assert!(crate::win::performance().is_ok_and(|(m, c)| m.is_some() && c.is_some()));
    }
}

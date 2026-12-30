//! Windows machine readings: machine-wide memory and commit, CPU time,
//! free disk and the UTC offset through winsafe's safe calls, the process
//! list through sysinfo. Every call that fails is an `Err` (or `None`), never a zero.

use crate::probe::{Need, Proc};
use winsafe as w;

/// A `(total, part)` pair in bytes; `None` when it overflows.
pub type Pair = Option<(u64, u64)>;

/// `(physical total, physical free)` and `(commit limit, commit in use)`,
/// machine-wide (`GetPerformanceInfo`).
pub fn performance() -> Result<(Pair, Pair), String> {
    let p = w::GetPerformanceInfo().map_err(|e| e.to_string())?;
    let page = p.PageSize as u64;
    let bytes = |a: usize, b: usize| crate::probe::pages(page, a as u64, b as u64);
    Ok((
        bytes(p.PhysicalTotal, p.PhysicalAvailable),
        bytes(p.CommitLimit, p.CommitTotal),
    ))
}

fn ticks(t: &w::FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

/// The machine's `(idle, kernel, user)` CPU time so far, in 100 ns ticks;
/// kernel time includes idle time. Windows counts only the calling
/// thread's processor group, so a full group (64 logical processors) may
/// not be the whole machine: unknown there rather than a wrong figure.
pub fn system_times() -> Result<(u64, u64, u64), String> {
    if w::GetNativeSystemInfo().dwNumberOfProcessors >= 64 {
        return Err("more than one processor group may exist".into());
    }
    let (i, k, u) = w::GetSystemTimes().map_err(|e| e.to_string())?;
    Ok((ticks(&i), ticks(&k), ticks(&u)))
}

/// Bytes free to aiq on the volume holding `dir`.
pub fn disk_free(dir: &std::path::Path) -> Result<u64, String> {
    let path = dir
        .to_str()
        .ok_or("the home folder's path is not Unicode")?;
    let mut free = 0u64;
    w::GetDiskFreeSpaceEx(Some(path), Some(&mut free), None, None).map_err(|e| e.to_string())?;
    Ok(free)
}

/// Every process now, through sysinfo: winsafe 0.0.29 loses the Toolhelp
/// snapshot handle at the end of a listing, which a long-running aiq
/// cannot afford. Each read uses its own table, dropped at once. A
/// process that cannot be opened keeps its pid, parent and name; the
/// counters `need` asks for are `None`.
pub fn processes(need: Need) -> Result<Vec<Proc>, String> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
    let mut s = System::new().map_err(|e| e.to_string())?;
    let kind = ProcessRefreshKind::nothing().without_tasks();
    let kind = match need {
        Need::Names => kind,
        Need::Cpu => kind.with_cpu(),
        Need::Memory => kind.with_memory(),
    };
    s.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    Ok(s.processes()
        .iter()
        .map(|(pid, p)| {
            // A start time of 0 means the process could not be opened,
            // so its counters were never read.
            let opened = p.start_time() > 0;
            let bytes = p.virtual_memory();
            Proc {
                pid: pid.as_u32(),
                parent: p.parent().map(|q| q.as_u32()),
                name: p.name().to_string_lossy().into_owned(),
                cpu_ms: (opened && matches!(need, Need::Cpu)).then(|| p.accumulated_cpu_time()),
                started: (opened && !matches!(need, Need::Names)).then(|| p.start_time()),
                mb: (opened && matches!(need, Need::Memory) && bytes > 0)
                    .then_some(bytes as f64 / 1_048_576.0),
            }
        })
        .collect())
}

/// Minutes east of UTC now, daylight saving time included.
pub fn utc_offset_minutes() -> Result<i64, String> {
    let utc = w::GetSystemTime();
    let local = w::SystemTimeToTzSpecificLocalTime(None, &utc).map_err(|e| e.to_string())?;
    let a = w::SystemTimeToFileTime(&utc).map_err(|e| e.to_string())?;
    let b = w::SystemTimeToFileTime(&local).map_err(|e| e.to_string())?;
    Ok(crate::probe::offset_minutes(ticks(&a), ticks(&b)))
}

/// Turns on escape codes for the console behind stdout or stderr; false
/// when that stream is no console or an old one that cannot take them.
/// The setting is the window's, so it also holds for the programs in it.
pub fn console_escapes(stderr: bool) -> bool {
    use w::co::{CONSOLE, STD_HANDLE};
    let which = if stderr {
        STD_HANDLE::ERROR
    } else {
        STD_HANDLE::OUTPUT
    };
    let Ok(mut guard) = w::HSTD::GetStdHandle(which) else {
        return false;
    };
    // The guard would close the process's own stdout or stderr.
    let h = guard.leak();
    let Ok(mode) = h.GetConsoleMode() else {
        return false;
    };
    let want =
        mode | CONSOLE::ENABLE_PROCESSED_OUTPUT | CONSOLE::ENABLE_VIRTUAL_TERMINAL_PROCESSING;
    mode == want || h.SetConsoleMode(want).is_ok()
}

/// When process `pid` was created, in 100 ns ticks; `None` when there is
/// no such process, it has ended, or it cannot be read.
pub fn born(pid: u32) -> Option<u64> {
    let h = w::HPROCESS::OpenProcess(w::co::PROCESS::QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    times(&h).filter(|t| !t.1).map(|t| t.0)
}

/// When it was created, and whether it has ended (somebody's open handle
/// keeps an ended process known).
fn times(h: &w::HPROCESS) -> Option<(u64, bool)> {
    let (created, exited, _, _) = h.GetProcessTimes().ok()?;
    Some((ticks(&created), ticks(&exited) != 0))
}

/// Ends the process `pid` created at `at`, and those it started, each
/// through the one handle its creation time was read from, so a pid
/// another process has by now is never hit. Without that very process
/// alive, whose children are whose is a guess: nothing is ended. A held
/// handle keeps its pid from being given away, so a second listing says
/// whose child each held process really is.
pub fn stop_tree(pid: u32, at: u64) {
    let open = |p: u32| {
        let rights = w::co::PROCESS::QUERY_LIMITED_INFORMATION | w::co::PROCESS::TERMINATE;
        let h = w::HPROCESS::OpenProcess(rights, false, p).ok()?;
        let (created, ended) = times(&h)?;
        (!ended).then_some((h, created))
    };
    let Some(root) = open(pid).filter(|(_, created)| *created == at) else {
        return;
    };
    let all = processes(Need::Names).unwrap_or_default();
    let mut tree = vec![(pid, root)];
    let mut next = 0;
    while next < tree.len() {
        let (parent, since) = (tree[next].0, tree[next].1.1);
        next += 1;
        for p in all.iter().filter(|p| p.parent == Some(parent)) {
            if tree.iter().any(|(known, _)| *known == p.pid) {
                continue;
            }
            // Older than its parent: the parent's pid was another's before.
            if let Some(c) = open(p.pid).filter(|(_, created)| *created >= since) {
                tree.push((p.pid, c));
            }
        }
    }
    let now = processes(Need::Names).unwrap_or_default();
    let mut ours = vec![pid];
    for (p, (h, _)) in &tree {
        let parent = now.iter().find(|n| n.pid == *p).and_then(|n| n.parent);
        if *p != pid && !parent.is_some_and(|q| ours.contains(&q)) {
            continue;
        }
        ours.push(*p);
        let _ = h.TerminateProcess(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asking_for_escape_codes_leaves_stdout_open() {
        use std::io::Write;
        for stderr in [false, true, false] {
            let first = console_escapes(stderr);
            assert_eq!(first, console_escapes(stderr));
        }
        // The raw handle, not `println!`, which the test harness captures.
        assert!(std::io::stdout().write_all(b"\n").is_ok());
        assert!(std::io::stdout().flush().is_ok());
    }

    fn at(y: u16, mo: u16, d: u16, h: u16, mi: u16) -> u64 {
        let st = w::SYSTEMTIME {
            wYear: y,
            wMonth: mo,
            wDay: d,
            wHour: h,
            wMinute: mi,
            ..Default::default()
        };
        let Ok(ft) = w::SystemTimeToFileTime(&st) else {
            panic!("bad date");
        };
        ticks(&ft)
    }

    #[test]
    fn the_offset_holds_across_midnight_and_the_year_end() {
        let off = crate::probe::offset_minutes;
        assert_eq!(off(at(2026, 12, 31, 23, 30), at(2027, 1, 1, 1, 30)), 120);
        assert_eq!(off(at(2027, 1, 1, 1, 0), at(2026, 12, 31, 21, 30)), -210);
        assert_eq!(off(at(2026, 3, 1, 20, 0), at(2026, 3, 2, 1, 45)), 345);
    }

    #[test]
    fn the_cpu_counters_move_forward() {
        let Ok(a) = system_times() else {
            return; // a machine with a full processor group says unknown
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        let Ok(b) = system_times() else {
            panic!("second read failed");
        };
        assert!(crate::probe::cpu_between(a, b).is_some_and(|c| (0.0..=100.0).contains(&c)));
    }
}

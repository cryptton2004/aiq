//! Windows machine readings through winsafe's safe calls: machine-wide
//! memory and commit, CPU time, free disk, the process list and the UTC
//! offset. Every call that fails is an `Err` (or `None`), never a zero.

use crate::probe::{Need, Proc};
use winsafe::{self as w, co};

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

/// Every process now. A process that cannot be opened keeps its pid,
/// parent and name; the counters `need` asks for are `None`.
pub fn processes(need: Need) -> Result<Vec<Proc>, String> {
    let mut snap = w::HPROCESSLIST::CreateToolhelp32Snapshot(co::TH32CS::SNAPPROCESS, None)
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for pe in snap.iter_processes() {
        let pe = pe.map_err(|e| e.to_string())?;
        let pid = pe.th32ProcessID;
        let mut p = Proc {
            pid,
            parent: (pe.th32ParentProcessID != 0).then_some(pe.th32ParentProcessID),
            name: pe.szExeFile(),
            cpu_ms: None,
            started: None,
            mb: None,
        };
        if !matches!(need, Need::Names)
            && let Ok(h) =
                w::HPROCESS::OpenProcess(co::PROCESS::QUERY_LIMITED_INFORMATION, false, pid)
        {
            match need {
                Need::Cpu => {
                    if let Ok((created, _, kernel, user)) = h.GetProcessTimes() {
                        p.cpu_ms = Some((ticks(&kernel) + ticks(&user)) / 10_000);
                        p.started = Some(ticks(&created));
                    }
                }
                Need::Memory => {
                    if let Ok(m) = h.GetProcessMemoryInfo() {
                        p.mb = Some(m.PrivateUsage as f64 / 1_048_576.0);
                    }
                }
                Need::Names => {}
            }
        }
        out.push(p);
    }
    Ok(out)
}

/// Minutes east of UTC now, daylight saving time included.
pub fn utc_offset_minutes() -> Result<i64, String> {
    let utc = w::GetSystemTime();
    let local = w::SystemTimeToTzSpecificLocalTime(None, &utc).map_err(|e| e.to_string())?;
    let a = w::SystemTimeToFileTime(&utc).map_err(|e| e.to_string())?;
    let b = w::SystemTimeToFileTime(&local).map_err(|e| e.to_string())?;
    Ok(crate::probe::offset_minutes(ticks(&a), ticks(&b)))
}

#[cfg(test)]
mod tests {
    use super::*;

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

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
    let bytes =
        |a: usize, b: usize| Some(((a as u64).checked_mul(page)?, (b as u64).checked_mul(page)?));
    Ok((
        bytes(p.PhysicalTotal, p.PhysicalAvailable),
        bytes(p.CommitLimit, p.CommitTotal),
    ))
}

fn ticks(t: &w::FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

/// The machine's `(idle, kernel, user)` CPU time so far, in 100 ns ticks;
/// kernel time includes idle time.
pub fn system_times() -> Result<(u64, u64, u64), String> {
    let (i, k, u) = w::GetSystemTimes().map_err(|e| e.to_string())?;
    Ok((ticks(&i), ticks(&k), ticks(&u)))
}

/// Bytes free to aiq on the volume holding `dir`.
pub fn disk_free(dir: &std::path::Path) -> Result<u64, String> {
    let mut free = 0u64;
    w::GetDiskFreeSpaceEx(Some(&dir.to_string_lossy()), Some(&mut free), None, None)
        .map_err(|e| e.to_string())?;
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

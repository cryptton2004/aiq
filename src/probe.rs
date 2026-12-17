//! The process list read inside aiq (sysinfo), never by starting a helper
//! process. Each read uses its own short-lived table, dropped at once, so
//! no handle or old name outlives the read; it runs on its own thread with
//! a deadline, one at a time. A read that fails, times out or does not
//! show aiq itself is `None`: callers treat that as unknown.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::Duration;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

/// The longest a caller waits for one read.
const LIMIT: Duration = Duration::from_secs(15);
/// Reads running now, at most [`MAX_READS`]: reads stuck in the OS never
/// pile up threads.
static READS: AtomicUsize = AtomicUsize::new(0);
const MAX_READS: usize = 3;

/// What a read fills in besides pid, parent and name.
#[derive(Clone, Copy)]
pub enum Need {
    /// Liveness: names only.
    Names,
    /// The gate hang check: CPU time.
    Cpu,
    /// Top memory users: private bytes (Windows) or resident memory.
    Memory,
}

/// One running process.
#[derive(Debug, Clone)]
pub struct Proc {
    pub pid: u32,
    pub parent: Option<u32>,
    /// The image name as the OS gives it (`Claude.exe`).
    pub name: String,
    /// CPU time used so far (ms); `None` when the process could not be
    /// opened, which a zero would hide.
    pub cpu_ms: Option<u64>,
    /// Memory in MB; `None` when it could not be read.
    pub mb: Option<f64>,
}

/// Every process now, or `None` when the list cannot be trusted.
pub fn processes(need: Need) -> Option<Vec<Proc>> {
    if READS.fetch_add(1, Ordering::AcqRel) >= MAX_READS {
        READS.fetch_sub(1, Ordering::AcqRel);
        return None;
    }
    let (tx, rx) = mpsc::channel();
    let started = std::thread::Builder::new()
        .name("aiq-probe".into())
        .spawn(move || {
            let out = read(need);
            READS.fetch_sub(1, Ordering::AcqRel);
            let _ = tx.send(out);
        });
    if started.is_err() {
        READS.fetch_sub(1, Ordering::AcqRel);
        return None;
    }
    rx.recv_timeout(LIMIT).ok().flatten()
}

fn read(need: Need) -> Option<Vec<Proc>> {
    let mut s = System::new().ok()?;
    let kind = ProcessRefreshKind::nothing().without_tasks();
    let kind = match need {
        Need::Names => kind,
        Need::Cpu => kind.with_cpu(),
        Need::Memory => kind.with_memory(),
    };
    s.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    let me = std::process::id();
    let list: Vec<Proc> = s
        .processes()
        .iter()
        .map(|(pid, p)| {
            // A start time of 0 means the process could not be opened, so
            // its counters were never read.
            let opened = p.start_time() > 0;
            let bytes = if cfg!(windows) {
                p.virtual_memory()
            } else {
                p.memory()
            };
            Proc {
                pid: pid.as_u32(),
                parent: p.parent().map(|q| q.as_u32()),
                name: p.name().to_string_lossy().into_owned(),
                cpu_ms: (opened && matches!(need, Need::Cpu)).then(|| p.accumulated_cpu_time()),
                mb: (matches!(need, Need::Memory) && bytes > 0).then(|| bytes as f64 / 1_048_576.0),
            }
        })
        .collect();
    list.iter().any(|p| p.pid == me).then_some(list)
}

/// The machine's CPU use (%) since the last call; `None` on the first
/// call, which only starts the count, so an unprimed reading never shows
/// as an idle machine. Only the sampler calls it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn cpu() -> Option<f64> {
    static CPU: Mutex<Option<System>> = Mutex::new(None);
    let mut g = CPU.lock().ok()?;
    match g.as_mut() {
        Some(s) => {
            s.refresh_cpu_usage();
            Some(f64::from(s.global_cpu_usage()))
        }
        None => {
            let mut s = System::new().ok()?;
            s.refresh_cpu_usage();
            *g = Some(s);
            None
        }
    }
}

/// The CPU time (ms) of `root` and every process below it; `None` when
/// `root` is not listed or any of them could not be read, so an unreadable
/// process never makes a busy tree look still.
pub fn tree_cpu(procs: &[Proc], root: u32) -> Option<u64> {
    let mut sum = procs.iter().find(|p| p.pid == root)?.cpu_ms?;
    let mut todo = vec![root];
    let mut seen = vec![root];
    while let Some(parent) = todo.pop() {
        for p in procs.iter().filter(|p| p.parent == Some(parent)) {
            if seen.contains(&p.pid) {
                continue;
            }
            seen.push(p.pid);
            todo.push(p.pid);
            sum += p.cpu_ms?;
        }
    }
    Some(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, parent: u32, cpu: Option<u64>) -> Proc {
        Proc {
            pid,
            parent: Some(parent),
            name: format!("p{pid}"),
            cpu_ms: cpu,
            mb: None,
        }
    }

    #[test]
    fn the_first_cpu_reading_only_starts_the_count() {
        assert_eq!(cpu(), None);
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
        assert!(cpu().is_some_and(|c| (0.0..=100.0).contains(&c)));
    }

    #[test]
    fn a_tree_with_an_unreadable_process_has_no_cpu_figure() {
        let procs = vec![
            p(10, 1, Some(5)),
            p(11, 10, Some(7)),
            p(12, 11, Some(1)),
            p(20, 1, None),
        ];
        assert_eq!(tree_cpu(&procs, 10), Some(13));
        assert_eq!(tree_cpu(&procs, 99), None);
        let mut hidden = procs.clone();
        hidden[2].cpu_ms = None;
        assert_eq!(tree_cpu(&hidden, 10), None);
        // An unreadable process outside the tree changes nothing.
        assert_eq!(tree_cpu(&procs, 11), Some(8));
    }

    #[test]
    fn a_read_lists_this_process_with_its_parent_and_counters() {
        let me = std::process::id();
        let mut spin = 0u64;
        let t = std::time::Instant::now();
        while t.elapsed() < Duration::from_millis(50) {
            spin = spin.wrapping_add(1);
        }
        assert!(spin > 0);
        let cpu = processes(Need::Cpu).unwrap_or_default();
        let Some(mine) = cpu.iter().find(|p| p.pid == me) else {
            panic!("own pid {me} not listed");
        };
        assert!(mine.parent.is_some() && !mine.name.is_empty());
        assert!(mine.cpu_ms.is_some() && mine.mb.is_none());
        let mem = processes(Need::Memory).unwrap_or_default();
        let Some(mine) = mem.iter().find(|p| p.pid == me) else {
            panic!("own pid {me} not listed");
        };
        assert!(mine.mb.is_some_and(|m| m > 0.0) && mine.cpu_ms.is_none());
    }
}

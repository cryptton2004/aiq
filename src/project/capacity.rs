//! How many worker slots a project may use now and which limit binds: its
//! `workers`, the machine-wide cap less other projects' jobs, the slots
//! fair share keeps for others, and agents' slots. The scheduler and every
//! page read this one answer, so a page never works the number out again.

use crate::config::{Config, Repo};
use crate::db::{self, Db};
use crate::error::Result;
use serde_json::{Value, json};

pub mod decided;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// The project's own `workers`.
    Own,
    /// The machine-wide cap, less the jobs other projects run here.
    Machine,
    /// Slots fair share keeps for other projects.
    FairShare,
}

#[derive(Debug, Clone)]
pub struct Capacity {
    pub own: usize,
    pub machine_cap: Option<usize>,
    /// Local jobs of other projects (they count against the cap).
    pub elsewhere: usize,
    /// Projects fair share keeps a slot for.
    pub kept: Vec<String>,
    /// Slots on this PC.
    pub local: usize,
    /// Agents' slots for this project.
    pub remote: usize,
    pub slots: usize,
    /// What binds the local slots below `own`.
    pub limit: Limit,
}

/// The local slots and the limit that binds them. Fair share only splits
/// a machine-wide cap; the cap binds first when it alone leaves fewer
/// slots than `own`.
pub fn split(own: usize, cap: Option<usize>, elsewhere: usize, kept: usize) -> (usize, Limit) {
    let Some(cap) = cap else {
        return (own, Limit::Own);
    };
    let free = cap.saturating_sub(elsewhere);
    let mine = free.saturating_sub(kept);
    if mine >= own {
        (own, Limit::Own)
    } else if free < own {
        (mine, Limit::Machine)
    } else {
        (mine, Limit::FairShare)
    }
}

/// This project's capacity now.
pub fn of(repo: &Repo, own: usize) -> Result<Capacity> {
    let cap = crate::project::machine_cap()?;
    let (elsewhere, kept) = match cap {
        None => (0, Vec::new()),
        Some(_) => {
            let c = db::open()?;
            let n: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM jobs WHERE project != ?1 AND state IN ('starting', 'running')
                     AND json_extract(data, '$.machine') IS NULL",
                    rusqlite::params![repo.project],
                    |r| r.get(0),
                )
                .db()?;
            (
                usize::try_from(n).unwrap_or(usize::MAX),
                crate::share::kept_for_others(&repo.project)?,
            )
        }
    };
    let (local, limit) = split(own, cap, elsewhere, kept.len());
    // Agents add their slots: the free ones, and those this project's jobs
    // hold there.
    let remote = crate::machines::remote_slots(&repo.project)?;
    Ok(Capacity {
        own,
        machine_cap: cap,
        elsewhere,
        kept,
        local,
        remote,
        slots: local + remote,
        limit,
    })
}

pub fn of_cfg(repo: &Repo, cfg: &Config) -> Result<Capacity> {
    of(repo, cfg.num("workers")? as usize)
}

impl Capacity {
    /// The scheduler's reason when the local limit holds a start.
    pub fn busy_reason(&self) -> Option<String> {
        let cap = self.machine_cap?;
        match self.limit {
            Limit::Own => None,
            Limit::Machine => Some(format!(
                "the machine's {cap} workers are busy ({} in other projects)",
                self.elsewhere
            )),
            Limit::FairShare => Some(format!(
                "fair share: {} slot(s) kept for {} (less recent worker time for its weight)",
                self.kept.len().min(cap.saturating_sub(self.elsewhere)),
                self.kept.join(", ")
            )),
        }
    }

    /// The limit, said as a limit (it holds whether or not slots are full),
    /// for pages; none while the project's own `workers` binds.
    pub fn limit_text(&self) -> Option<String> {
        let cap = self.machine_cap?;
        let agents = if self.remote > 0 {
            format!("; agents add {} slot(s)", self.remote)
        } else {
            String::new()
        };
        match self.limit {
            Limit::Own => None,
            Limit::Machine => Some(format!(
                "the machine-wide cap is {cap} worker(s) over every project ({} in use by other \
                 projects); this project's workers is {}{agents}",
                self.elsewhere, self.own
            )),
            Limit::FairShare => Some(format!(
                "fair share keeps {} slot(s) for {}; this project's workers is {}{agents}",
                self.kept.len(),
                self.kept.join(", "),
                self.own
            )),
        }
    }

    pub fn json(&self) -> Value {
        json!({"own": self.own, "machine_cap": self.machine_cap, "local": self.local,
            "remote": self.remote, "kept": self.kept, "slots": self.slots,
            "limit": match self.limit { Limit::Own => "own", Limit::Machine => "machine", Limit::FairShare => "fair share" },
            "limit_text": self.limit_text()})
    }
}

/// Slots this project's jobs hold now, as the scheduler counts them: every
/// starting or running job but gates (paused builds hold none).
pub fn occupied(project: &str) -> Result<usize> {
    let c = db::open()?;
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE project = ?1 AND kind != 'gate'
             AND state IN ('starting', 'running')",
            rusqlite::params![project],
            |r| r.get(0),
        )
        .db()?;
    Ok(usize::try_from(n).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::{Limit, split};

    #[test]
    fn no_cap_leaves_the_projects_own_workers() {
        assert_eq!(split(4, None, 3, 2), (4, Limit::Own));
    }

    #[test]
    fn a_cap_below_workers_binds_as_the_machine() {
        assert_eq!(split(4, Some(2), 0, 0), (2, Limit::Machine));
        assert_eq!(split(4, Some(2), 2, 0), (0, Limit::Machine));
        // No slot left at all: the machine, not fair share.
        assert_eq!(split(4, Some(2), 2, 1), (0, Limit::Machine));
    }

    #[test]
    fn fair_share_alone_is_said_as_fair_share() {
        assert_eq!(split(4, Some(4), 0, 1), (3, Limit::FairShare));
    }

    #[test]
    fn a_cap_at_or_above_workers_does_not_bind() {
        assert_eq!(split(2, Some(4), 1, 1), (2, Limit::Own));
        assert_eq!(split(4, Some(4), 0, 0), (4, Limit::Own));
    }
}

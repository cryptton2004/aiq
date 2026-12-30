//! When a build has read enough. It is stuck when it read `stuck_tokens`
//! and changed no file, and it ends at `build_tokens_max` whatever it
//! does. Both are fixed settings: a limit that follows recent builds
//! measures which issues ran last.

use super::Meter;
use serde_json::Value;
use std::path::Path;

/// How a build stopped at its token limit says why.
pub const CEILING: &str = "stopped at the token ceiling: ";
/// What older aiq wrote when only rework had a ceiling.
const CEILING_OLD: &str = "stopped at the rework ceiling: ";
/// How a build that changes nothing says why it was stopped.
pub const STUCK: &str = "stopped as stuck: ";

/// A job's stop reason says it stopped at its ceiling (either wording).
pub fn at_ceiling(why: &str) -> bool {
    why.starts_with(CEILING) || why.starts_with(CEILING_OLD)
}

pub fn is_stuck(why: &str) -> bool {
    why.starts_with(STUCK)
}

/// The token limits of one run, and what they have seen so far.
pub struct Limits {
    max: i64,
    /// What the session had read before this run.
    before: i64,
    stuck: i64,
    /// This run's count when its files last changed.
    mark: i64,
    /// The count at which the files are looked at next.
    next: i64,
    files: Option<String>,
}

impl Limits {
    /// Those of a job with data `d`, in its folder `dir`.
    pub fn of(d: &Value, dir: &Path) -> Limits {
        let n = |k: &str| d[k].as_i64().unwrap_or(0);
        let stuck = n("stuck_tokens");
        Limits {
            max: n("ceiling"),
            before: n("ceiling_from"),
            stuck,
            mark: 0,
            next: stuck / 5,
            files: (stuck > 0).then(|| fingerprint(dir)).flatten(),
        }
    }

    /// Why the engine must stop now, if it must.
    pub fn over(&mut self, meter: &Meter) -> Option<String> {
        let read = self.before + meter.total_in;
        if self.max > 0 && read >= self.max {
            return Some(format!(
                "{CEILING}{read} tokens read, over the limit of {} (build_tokens_max); the rest \
                 goes to a new session with a tight brief",
                self.max
            ));
        }
        if self.stuck <= 0 || meter.total_in < self.next {
            return None;
        }
        let files = fingerprint(&meter.dir);
        self.looked(meter.total_in, files, meter.background)
    }

    /// The files read as `files` after `read` tokens. Files that could not
    /// be read say nothing, and a wait for a background command is no
    /// stand-still.
    fn looked(&mut self, read: i64, files: Option<String>, background: bool) -> Option<String> {
        self.next = read + (self.stuck / 5).max(1);
        files.as_ref()?;
        if files != self.files {
            self.files = files;
            self.mark = read;
            return None;
        }
        let still = read - self.mark;
        if still < self.stuck {
            // Not later than the limit itself.
            self.next = self.next.min(self.mark + self.stuck);
            return None;
        }
        (!background).then(|| {
            format!(
                "{STUCK}no file changed while it read {still} tokens (stuck_tokens = {})",
                self.stuck
            )
        })
    }
}

/// What the folder's files look like: its commit, a hash of the changes to
/// tracked files, and each untracked file's name, size and time. Ignored
/// files never count. `None` when git cannot say.
fn fingerprint(dir: &Path) -> Option<String> {
    let git = |args: &[&str]| {
        let mut all = vec!["--no-optional-locks"];
        all.extend(args);
        crate::git::run(dir, &all).ok().filter(|r| r.ok)
    };
    let head = git(&["rev-parse", "HEAD"])?.out().trim().to_string();
    let diff = git(&["diff", "--no-ext-diff", "--binary", "HEAD"])?.stdout;
    let status = git(&["status", "--porcelain", "-z", "-uall"])?.stdout;
    let mut all = format!("{head}\n{}\n", crate::sha256::hex(&diff));
    for entry in crate::git::split_z(&status) {
        if let Some(path) = entry.strip_prefix("?? ") {
            let meta = std::fs::metadata(dir.join(path)).ok();
            let size = meta.as_ref().map(|m| m.len());
            all.push_str(&format!(
                "{path} {size:?} {:?}\n",
                meta.and_then(|m| m.modified().ok())
            ));
        }
    }
    Some(crate::sha256::hex(all.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(stuck: i64) -> Limits {
        Limits {
            max: 0,
            before: 0,
            stuck,
            mark: 0,
            next: stuck / 5,
            files: Some("a".into()),
        }
    }

    #[test]
    fn a_change_moves_the_mark_and_a_failed_look_does_not() {
        let f = |s: &str| Some(s.to_string());
        let mut l = limits(100);
        assert_eq!(l.looked(20, f("a"), false), None);
        assert_eq!(l.next, 40);
        assert_eq!(l.looked(90, f("b"), false), None);
        assert_eq!(l.looked(180, f("b"), false), None);
        assert_eq!(l.next, 190, "not later than the limit");
        assert_eq!(l.looked(195, None, false), None);
        assert_eq!(l.looked(200, f("b"), true), None, "a command still runs");
        let why = l.looked(230, f("b"), false).unwrap();
        assert!(is_stuck(&why) && why.contains("read 140 tokens"), "{why}");
    }

    #[test]
    fn the_limit_counts_what_the_session_read_before() {
        let mut l = Limits {
            max: 1_000,
            before: 700,
            ..limits(0)
        };
        let mut m = Meter {
            total_in: 299,
            ..Meter::default()
        };
        assert_eq!(l.over(&m), None);
        m.total_in = 300;
        let why = l.over(&m).unwrap();
        assert!(
            at_ceiling(&why) && why.contains("1000 tokens read"),
            "{why}"
        );
    }
}

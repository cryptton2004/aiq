//! Reads asked again within one unit of work are answered once.
//!
//! One tick asked git and ait about 35 times, and 28% of those calls
//! repeated a read the same tick had already made (measured over the
//! scenario suite, 2026-12-17). Each start costs tens of ms on Windows.
//! Inside [`scope`] (each half of a tick, `aiq status`) and [`git_scope`]
//! (a dashboard route), a read-only git or ait call is answered from
//! memory when the same call was made in the same scope less than
//! [`MAX_AGE`] ago.
//!
//! What keeps an answer honest:
//! - a write by aiq forgets: any other git call forgets git's answers, any
//!   ait call that is not a read forgets ait's;
//! - starting any other program (a gate, an engine, a worker) through
//!   `proc::command` forgets everything, so what it changed is read anew;
//! - a check that decides to delete something runs in [`fresh`], which
//!   neither answers from memory nor keeps what it reads;
//! - errors are never kept, and nothing outlives the scope.

use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How long an answer is reused: a bound on cost, not on correctness
/// (that comes from forgetting at writes and program starts).
pub const MAX_AGE: Duration = Duration::from_secs(3);

type GitKey = (PathBuf, Vec<String>);

thread_local! {
    static GIT_ON: Cell<u32> = const { Cell::new(0) };
    static AIT_ON: Cell<u32> = const { Cell::new(0) };
    static FRESH: Cell<u32> = const { Cell::new(0) };
    static GIT: RefCell<HashMap<GitKey, (Instant, crate::git::Run)>> = RefCell::new(HashMap::new());
    static AIT: RefCell<HashMap<String, (Instant, Value)>> = RefCell::new(HashMap::new());
}

/// Ends one level of a scope or of [`fresh`]; the outermost scope's end
/// forgets everything.
struct Level {
    counters: &'static [&'static std::thread::LocalKey<Cell<u32>>],
}

impl Drop for Level {
    fn drop(&mut self) {
        for c in self.counters {
            c.with(|n| n.set(n.get().saturating_sub(1)));
        }
        if GIT_ON.with(Cell::get) == 0 {
            GIT.with(|m| m.borrow_mut().clear());
        }
        if AIT_ON.with(Cell::get) == 0 {
            AIT.with(|m| m.borrow_mut().clear());
        }
    }
}

fn enter(counters: &'static [&'static std::thread::LocalKey<Cell<u32>>]) -> Level {
    for c in counters {
        c.with(|n| n.set(n.get() + 1));
    }
    Level { counters }
}

/// Runs `f` with this thread's git and ait reads remembered.
pub fn scope<T>(f: impl FnOnce() -> T) -> T {
    let _level = enter(&[&GIT_ON, &AIT_ON]);
    f()
}

/// Runs `f` with this thread's git reads remembered; ait is left to its
/// own cache (`aiq serve` checks ait's head before reusing an answer).
pub fn git_scope<T>(f: impl FnOnce() -> T) -> T {
    let _level = enter(&[&GIT_ON]);
    f()
}

/// Runs `f` reading git and ait anew: for a check whose answer deletes
/// something (a worktree, a branch), which must see what is there now.
pub fn fresh<T>(f: impl FnOnce() -> T) -> T {
    let _level = enter(&[&FRESH]);
    f()
}

fn git_on() -> bool {
    GIT_ON.with(Cell::get) > 0 && FRESH.with(Cell::get) == 0
}

fn ait_on() -> bool {
    AIT_ON.with(Cell::get) > 0 && FRESH.with(Cell::get) == 0
}

/// Another program started: whatever it changes is read anew.
pub fn forget() {
    forget_git();
    forget_ait();
}

pub fn forget_git() {
    GIT.with(|m| m.borrow_mut().clear());
}

pub fn forget_ait() {
    AIT.with(|m| m.borrow_mut().clear());
}

pub fn git_get(dir: &std::path::Path, args: &[&str]) -> Option<crate::git::Run> {
    if !git_on() {
        return None;
    }
    let key = (dir.to_path_buf(), owned(args));
    GIT.with(|m| {
        m.borrow()
            .get(&key)
            .filter(|(at, _)| at.elapsed() < MAX_AGE)
            .map(|(_, r)| r.clone())
    })
}

pub fn git_put(dir: &std::path::Path, args: &[&str], r: &crate::git::Run) {
    if git_on() {
        let key = (dir.to_path_buf(), owned(args));
        GIT.with(|m| m.borrow_mut().insert(key, (Instant::now(), r.clone())));
    }
}

pub fn ait_get(key: &str) -> Option<Value> {
    if !ait_on() {
        return None;
    }
    AIT.with(|m| {
        m.borrow()
            .get(key)
            .filter(|(at, _)| at.elapsed() < MAX_AGE)
            .map(|(_, v)| v.clone())
    })
}

pub fn ait_put(key: String, v: &Value) {
    if ait_on() {
        AIT.with(|m| m.borrow_mut().insert(key, (Instant::now(), v.clone())));
    }
}

fn owned(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(out: &str) -> crate::git::Run {
        crate::git::Run {
            ok: true,
            stdout: out.as_bytes().to_vec(),
            stderr: String::new(),
        }
    }

    #[test]
    fn a_read_is_kept_only_inside_a_scope() {
        let d = std::path::Path::new("x");
        git_put(d, &["rev-parse", "HEAD"], &run("a"));
        assert!(git_get(d, &["rev-parse", "HEAD"]).is_none());
        scope(|| {
            git_put(d, &["rev-parse", "HEAD"], &run("a"));
            ait_put("k".into(), &json!(1));
            assert_eq!(git_get(d, &["rev-parse", "HEAD"]).unwrap().out(), "a");
            assert_eq!(ait_get("k"), Some(json!(1)));
            // A nested scope shares the answers and does not end them.
            scope(|| assert!(git_get(d, &["rev-parse", "HEAD"]).is_some()));
            assert!(ait_get("k").is_some());
        });
        scope(|| {
            assert!(git_get(d, &["rev-parse", "HEAD"]).is_none());
            assert!(ait_get("k").is_none());
        });
    }

    #[test]
    fn forgetting_and_fresh_reads_never_answer_from_memory() {
        let d = std::path::Path::new("y");
        scope(|| {
            git_put(d, &["log"], &run("a"));
            ait_put("k".into(), &json!(1));
            forget_ait();
            assert!(ait_get("k").is_none());
            assert!(git_get(d, &["log"]).is_some());
            fresh(|| {
                assert!(git_get(d, &["log"]).is_none());
                git_put(d, &["log"], &run("b"));
            });
            assert_eq!(git_get(d, &["log"]).unwrap().out(), "a");
            forget();
            assert!(git_get(d, &["log"]).is_none());
        });
    }

    #[test]
    fn a_git_scope_leaves_ait_alone() {
        git_scope(|| {
            ait_put("k".into(), &json!(1));
            assert!(ait_get("k").is_none());
        });
    }

    #[test]
    fn an_old_answer_is_asked_again() {
        let d = std::path::Path::new("z");
        scope(|| {
            let old = Instant::now().checked_sub(MAX_AGE + Duration::from_millis(1));
            if let Some(old) = old {
                GIT.with(|m| {
                    m.borrow_mut()
                        .insert((d.to_path_buf(), owned(&["log"])), (old, run("a")))
                });
                assert!(git_get(d, &["log"]).is_none());
            }
        });
    }
}

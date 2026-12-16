//! One `ait list` per project per scheduling pass.
//!
//! The scheduling half of a tick lists the tracker several times (four
//! sweeps and the starts of builds, reviews, frames and triage), each a
//! separate ait process. At a memory peak each launch could stall for up
//! to the 120 s limit, so ticks took up to 9 minutes and the other project
//! waited on the dispatch lock (2026-12-15). While a pass holds [`begin`]'s
//! guard, a plain list (`--state`, `--type`, `--prefix`, `--claimed`,
//! `--stale`, `--all`, `--limit`) is answered from one `ait list --all`,
//! filtered the way ait filters it. Nothing is kept past the pass, and any
//! write through aiq drops it, so the next list asks ait again. Every
//! other call (`next`, `show`, writes, lists with other options) goes to
//! ait as before.

use crate::error::Result;
use serde_json::{Value, json};
use std::cell::RefCell;

struct Snap {
    /// Which tracker (ait's command line and folder).
    tracker: String,
    /// Every issue, in ait's list order, once asked for.
    all: Option<Vec<Value>>,
    /// The one list came back full: ait may hold more issues than it
    /// returned, so filtering it could leave some out. Lists go to ait.
    full: bool,
}

/// The most issues one `ait list` returns (ait's own clamp).
pub const MOST: usize = 100_000;

thread_local! {
    static SNAP: RefCell<Option<Snap>> = const { RefCell::new(None) };
}

/// While it lives, lists of `tracker` on this thread share one answer.
pub struct Guard;

impl Drop for Guard {
    fn drop(&mut self) {
        SNAP.with(|s| *s.borrow_mut() = None);
    }
}

/// Starts a pass whose lists of `tracker` share one `ait list --all`.
pub fn begin(tracker: String) -> Guard {
    SNAP.with(|s| {
        *s.borrow_mut() = Some(Snap {
            tracker,
            all: None,
            full: false,
        })
    });
    Guard
}

/// A write went to ait: the next list asks it again.
pub fn written() {
    SNAP.with(|s| {
        if let Some(snap) = s.borrow_mut().as_mut() {
            snap.all = None;
        }
    });
}

/// The answer to `args` from the pass's list, fetching it once with
/// `fetch`; `None` when no pass is on for `tracker` or `args` is not a
/// list it can answer.
pub fn answer(
    tracker: &str,
    args: &[&str],
    fetch: impl FnOnce() -> Result<Value>,
) -> Option<Result<Value>> {
    let filter = Filter::parse(args)?;
    let on = SNAP.with(|s| {
        s.borrow()
            .as_ref()
            .is_some_and(|snap| snap.tracker == tracker && !snap.full)
    });
    if !on {
        return None;
    }
    let have = SNAP.with(|s| s.borrow().as_ref().and_then(|snap| snap.all.clone()));
    let all = match have {
        Some(a) => a,
        None => {
            let v = match fetch() {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let a = v["issues"].as_array().cloned().unwrap_or_default();
            // ait limits after it filters: a full list may leave out an
            // issue a filtered list would show, so this pass asks ait.
            let full = a.len() >= MOST;
            SNAP.with(|s| {
                if let Some(snap) = s.borrow_mut().as_mut() {
                    snap.full = full;
                    if !full {
                        snap.all = Some(a.clone());
                    }
                }
            });
            if full {
                return None;
            }
            a
        }
    };
    let issues: Vec<Value> = all
        .into_iter()
        .filter(|i| filter.keeps(i))
        .take(filter.limit)
        .collect();
    Some(Ok(json!({"count": issues.len(), "issues": issues})))
}

/// A list's options, as ait reads them.
#[derive(Debug, Default, PartialEq)]
struct Filter {
    states: Vec<String>,
    types: Vec<String>,
    prefix: Option<String>,
    claimed: bool,
    stale: bool,
    all: bool,
    limit: usize,
}

impl Filter {
    /// `None` for anything but a plain list.
    fn parse(args: &[&str]) -> Option<Filter> {
        let mut it = args.iter();
        if it.next() != Some(&"list") {
            return None;
        }
        let csv = |v: &str| -> Vec<String> {
            v.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_string)
                .collect()
        };
        let mut f = Filter {
            limit: 500,
            ..Filter::default()
        };
        while let Some(a) = it.next() {
            match *a {
                "--state" => f.states = csv(it.next()?),
                "--type" => f.types = csv(it.next()?),
                "--prefix" => f.prefix = Some(it.next()?.trim().to_ascii_uppercase()),
                "--limit" => {
                    f.limit = it.next()?.parse::<usize>().ok()?.clamp(1, 100_000);
                }
                "--claimed" => f.claimed = true,
                "--stale" => f.stale = true,
                "--all" => f.all = true,
                _ => return None,
            }
        }
        Some(f)
    }

    fn keeps(&self, i: &Value) -> bool {
        let s = |k: &str| i[k].as_str().unwrap_or("");
        let state = s("state");
        let claim = i["claim"]["status"].as_str().unwrap_or("");
        (if self.states.is_empty() {
            self.all || !(state == "done" || state == "dropped")
        } else {
            self.states.iter().any(|x| x == state)
        }) && self
            .prefix
            .as_ref()
            .is_none_or(|p| s("id").starts_with(&format!("{p}-")))
            && (self.types.is_empty() || self.types.iter().any(|t| t == s("type")))
            && (!self.claimed || claim == "live")
            && (!self.stale || claim == "stale")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(id: &str, state: &str, kind: &str, claim: &str) -> Value {
        json!({"id": id, "state": state, "type": kind,
            "claim": if claim.is_empty() { Value::Null } else { json!({"status": claim}) }})
    }

    fn ids(v: &Value) -> Vec<String> {
        v["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn lists_are_filtered_as_ait_filters_them() {
        let all = json!({"issues": [
            issue("A-1-00", "ready", "task", "live"),
            issue("A-1-01", "done", "task", "stale"),
            issue("A-1-02", "blocked", "review", ""),
            issue("B-1-00", "dropped", "task", ""),
            issue("B-1-01", "ready", "review", ""),
        ]});
        let _g = begin("t".into());
        let mut fetched = 0;
        let mut ask = |args: &[&str]| {
            answer("t", args, || {
                fetched += 1;
                Ok(all.clone())
            })
            .unwrap()
            .unwrap()
        };
        assert_eq!(
            ids(&ask(&["list", "--state", "dropped,done,released", "--all"])),
            ["A-1-01", "B-1-00"]
        );
        assert_eq!(
            ids(&ask(&[
                "list",
                "--state",
                "ready",
                "--claimed",
                "--limit",
                "1000"
            ])),
            ["A-1-00"]
        );
        assert_eq!(ids(&ask(&["list", "--stale", "--all"])), ["A-1-01"]);
        assert_eq!(
            ids(&ask(&["list", "--type", "review", "--limit", "1"])),
            ["A-1-02"]
        );
        assert_eq!(
            ids(&ask(&["list", "--prefix", "b"])),
            ["B-1-01"],
            "closed issues are hidden without --all"
        );
        assert_eq!(ids(&ask(&["list", "--all"])).len(), 5);
        assert_eq!(fetched, 1, "one ait call for the whole pass");
    }

    #[test]
    fn a_full_list_sends_this_pass_back_to_ait() {
        let many: Vec<Value> = (0..MOST)
            .map(|n| issue(&format!("A-{n}"), "done", "task", ""))
            .collect();
        let _g = begin("t".into());
        let mut fetched = 0;
        let full = answer("t", &["list", "--state", "ready"], || {
            fetched += 1;
            Ok(json!({"issues": many}))
        });
        assert!(
            full.is_none(),
            "a ready issue may sit past the first 100000"
        );
        let none = || -> Result<Value> { panic!("not fetched again") };
        assert!(answer("t", &["list", "--all"], none).is_none());
        assert_eq!(fetched, 1);
    }

    #[test]
    fn only_plain_lists_during_a_pass_of_that_tracker() {
        let none = || -> Result<Value> { Ok(json!({"issues": []})) };
        assert!(answer("t", &["list", "--all"], none).is_none(), "no pass");
        let _g = begin("t".into());
        assert!(answer("other", &["list", "--all"], none).is_none());
        assert!(answer("t", &["list", "--ready"], none).is_none());
        assert!(answer("t", &["list", "--parent", "A-1"], none).is_none());
        assert!(answer("t", &["show", "A-1-00"], none).is_none());
        assert!(answer("t", &["next", "--limit", "100"], none).is_none());
        assert!(answer("t", &["list", "--all"], none).is_some());
    }

    #[test]
    fn a_write_or_the_end_of_the_pass_drops_the_list() {
        let mut fetched = 0;
        {
            let _g = begin("t".into());
            let mut ask = || {
                answer("t", &["list", "--all"], || {
                    fetched += 1;
                    Ok(json!({"issues": []}))
                })
            };
            ask();
            ask();
            written();
            ask();
        }
        assert_eq!(fetched, 2);
        assert!(answer("t", &["list", "--all"], || Ok(json!({}))).is_none());
    }
}

//! A review that ends the same way as the one before it, with nothing
//! gained, waits for the owner instead of running again.
//!
//! One change's review ran eight times on a strong model, in two rounds of
//! four, each ending the same way (no verdict, or the same files left
//! unread); the second round came after the owner released the first
//! block (2026-12-15). Every finished review that ended without a usable
//! verdict records how it ended (`end` in its job's record); when no read
//! round can make progress, this end is compared with the last earlier
//! end of the same kind on the same change. The comparison reaches across an owner's
//! release, since it reads the jobs, not a counter.

use crate::config::Repo;
use crate::db::{self, Db};
use crate::error::Result;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

/// How a review ended without a usable verdict.
#[derive(Debug, PartialEq)]
pub(super) struct End {
    /// `unread`, `no-verdict` or `bad-verdict`.
    pub(super) class: &'static str,
    /// For `unread`: how many files were left unread.
    pub(super) unread: Option<i64>,
}

impl End {
    fn value(&self) -> Value {
        json!({"class": self.class, "unread": self.unread})
    }

    fn from_value(v: &Value) -> Option<End> {
        let class = match v["class"].as_str()? {
            "unread" => "unread",
            "no-verdict" => "no-verdict",
            "bad-verdict" => "bad-verdict",
            _ => return None,
        };
        Some(End {
            class,
            unread: v["unread"].as_i64(),
        })
    }

    /// Whether this end repeats `before` with nothing gained: the same
    /// way, and, for files left unread, no fewer of them.
    pub(super) fn repeats(&self, before: &End) -> bool {
        if self.class != before.class {
            return false;
        }
        match (self.unread, before.unread) {
            (Some(now), Some(then)) => now >= then,
            _ => true,
        }
    }
}

/// How a review whose verdict was refused (`why`) ended; `None` for an
/// end that is not the work's (the worker vanished, the claim was lost).
pub(super) fn end_of(why: &str) -> Option<End> {
    if why.contains("never read ") || why.contains("names no `read:` line for ") {
        let unread = why
            .split(|c: char| !c.is_ascii_digit())
            .find(|w| !w.is_empty())
            .and_then(|n| n.parse().ok());
        return Some(End {
            class: "unread",
            unread,
        });
    }
    if why.starts_with("it wrote no verdict") || why.starts_with("it wrote no `verdict:` line") {
        return Some(End {
            class: "no-verdict",
            unread: None,
        });
    }
    if why.starts_with("its verdict is `") || why.starts_with("it failed the change without") {
        return Some(End {
            class: "bad-verdict",
            unread: None,
        });
    }
    None
}

/// Records how job `job` ended, and returns how the last earlier review of
/// the same change that ended the same way (class) ended, if one did, so
/// alternating ends (unread, no verdict, unread) still meet. Jobs lost to
/// aiq's own faults are passed over.
pub(super) fn record(
    repo: &Repo,
    job: i64,
    issue: &str,
    change: (&str, &str),
    end: &End,
) -> Result<Option<End>> {
    let c = db::open()?;
    c.execute(
        "UPDATE jobs SET data = json_set(data, '$.end', json(?1)) WHERE id = ?2",
        params![end.value().to_string(), job],
    )
    .db()?;
    let before: Option<String> = c
        .query_row(
            "SELECT data FROM jobs WHERE project = ?1 AND kind = 'verify' AND issue = ?2
             AND id < ?3 AND state <> 'interrupted'
             AND json_extract(data, '$.base') = ?4 AND json_extract(data, '$.tip') = ?5
             AND json_extract(data, '$.end.class') = ?6
             ORDER BY id DESC LIMIT 1",
            params![repo.project, issue, job, change.0, change.1, end.class],
            |r| r.get(0),
        )
        .optional()
        .db()?;
    Ok(before
        .and_then(|d| serde_json::from_str::<Value>(&d).ok())
        .and_then(|d| End::from_value(&d["end"])))
}

/// The block's reason when a review ended the way the one before it did.
pub(super) fn reason(why: &str) -> String {
    format!("review ended the same way twice: {why} wake: owner")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ends_are_read_from_the_refusal() {
        let e = end_of("it never read 71 of the files the brief did not show: a.cs").unwrap();
        assert_eq!(e.class, "unread");
        assert_eq!(e.unread, Some(71));
        let e = end_of(
            "every finding was refuted, but the review never read 2 of the files the brief did not show",
        )
        .unwrap();
        assert_eq!(e.unread, Some(2));
        let e = end_of("its verdict names no `read:` line for 3 of the files").unwrap();
        assert_eq!((e.class, e.unread), ("unread", Some(3)));
        let e = end_of("it wrote no verdict (the engine exited with code 1)").unwrap();
        assert_eq!(e.class, "no-verdict");
        assert_eq!(
            end_of("it wrote no `verdict:` line").unwrap().class,
            "no-verdict"
        );
        assert_eq!(
            end_of("its verdict is `maybe`, not pass or fail")
                .unwrap()
                .class,
            "bad-verdict"
        );
        assert!(end_of("the worker process is gone (a crash)").is_none());
        assert!(end_of("it no longer holds the review").is_none());
    }

    #[test]
    fn only_the_same_end_with_nothing_gained_repeats() {
        let unread = |n| End {
            class: "unread",
            unread: Some(n),
        };
        let none = End {
            class: "no-verdict",
            unread: None,
        };
        assert!(unread(71).repeats(&unread(71)));
        assert!(unread(80).repeats(&unread(71)));
        assert!(!unread(40).repeats(&unread(71)), "fewer unread is progress");
        assert!(!unread(3).repeats(&none));
        assert!(none.repeats(&End {
            class: "no-verdict",
            unread: None
        }));
        let back = End::from_value(&unread(5).value()).unwrap();
        assert_eq!(back, unread(5));
        assert!(End::from_value(&Value::Null).is_none());
    }
}

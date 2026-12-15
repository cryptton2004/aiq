//! The rounds of one review: what a round that left files unread hands
//! the next (the files to supply, those already read), and how many of
//! the unread files' diffs fit the reviewer's context.

use super::Carry;
use serde_json::Value;

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

/// The next round of a review whose verdict left `unread` files unread,
/// with all of them to supply, or `None` when every one was supplied by an
/// earlier round. `proved` are the files this round proved read (when it
/// passed).
pub(super) fn next_round(data: &Value, unread: &[String], proved: &[String]) -> Option<Carry> {
    let mut before = strs(&data["supplied_before"]);
    before.extend(strs(&data["supplied"]));
    let fresh: Vec<String> = unread
        .iter()
        .filter(|f| !before.contains(f))
        .cloned()
        .collect();
    if fresh.is_empty() {
        return None;
    }
    let mut done = strs(&data["read_before"]);
    done.extend(
        proved
            .iter()
            .filter(|f| !done.contains(f))
            .cloned()
            .collect::<Vec<_>>(),
    );
    Some(Carry {
        supply: fresh,
        supplied_before: before,
        done,
    })
}

/// The files of `files` (their diffs `sizes` bytes) that a brief of
/// `brief` bytes can take while it stays in `room` tokens, in order; a
/// file that does not fit is passed over for the ones after it. When not
/// one fits, why.
pub(super) fn within(
    brief: u64,
    files: &[String],
    sizes: &[usize],
    room: u64,
) -> std::result::Result<Vec<String>, String> {
    let mut total = brief;
    let mut out = Vec::new();
    for (f, n) in files.iter().zip(sizes) {
        let n = *n as u64;
        if crate::context::tokens(total + n) <= room {
            total += n;
            out.push(f.clone());
        }
    }
    if out.is_empty() {
        let all = brief + sizes.iter().map(|n| *n as u64).sum::<u64>();
        return Err(
            crate::context::too_big("the brief with the unread files' diff", all, room)
                .unwrap_or_else(|| {
                    "the unread files' diff does not fit the engine's context".into()
                })
                .replace("the engine's context", "the reviewer's context"),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn rounds_carry_what_was_read_and_end_once_nothing_new_is_supplied() {
        let first = json!({"unshown": ["a", "b", "c"]});
        let next = next_round(&first, &names(&["b", "c"]), &names(&["a"])).unwrap();
        assert_eq!(next.supply, ["b", "c"]);
        assert_eq!(next.done, ["a"]);
        assert!(next.supplied_before.is_empty());
        // The second round was given b; it left c and d unread.
        let second = json!({"supplied": ["b"], "read_before": ["a"]});
        let next = next_round(&second, &names(&["c", "d"]), &names(&["b"])).unwrap();
        assert_eq!(next.supply, ["c", "d"]);
        assert_eq!(next.supplied_before, ["b"]);
        assert_eq!(next.done, ["a", "b"]);
        // Only files supplied before are left: no new round.
        let third = json!({"supplied": ["c"], "supplied_before": ["b"]});
        assert!(next_round(&third, &names(&["b", "c"]), &[]).is_none());
        assert!(next_round(&third, &[], &[]).is_none());
    }
}

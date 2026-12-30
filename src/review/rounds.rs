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

/// The next round of a review whose verdict left `unread` files unread
/// (`data` is its job's record), with all of them to supply, or `None`
/// when every one was asked for by an earlier round. `proved` are the
/// files this round proved read (when it passed).
pub(super) fn next_round(data: &Value, unread: &[String], proved: &[String]) -> Option<Carry> {
    let mut before = strs(&data["supplied_before"]);
    // What this round was asked to supply, shown whole or not (records
    // older than `supply_asked` only have what was shown).
    let asked = match data.get("supply_asked") {
        Some(a) => strs(a),
        None => strs(&data["supplied"]),
    };
    before.extend(
        asked
            .into_iter()
            .filter(|f| !before.contains(f))
            .collect::<Vec<_>>(),
    );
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
    let at = |k: &str| data[k].as_str().unwrap_or("").to_string();
    Some(Carry {
        supply: fresh,
        supplied_before: before,
        done,
        change: (at("base"), at("tip")),
    })
}

impl Carry {
    /// The same round again: the job of `data` never ran.
    pub(super) fn again(data: &Value) -> Carry {
        let at = |k: &str| data[k].as_str().unwrap_or("").to_string();
        Carry {
            supply: strs(&data["supply_asked"]),
            supplied_before: strs(&data["supplied_before"]),
            done: strs(&data["read_before"]),
            change: (at("base"), at("tip")),
        }
    }

    /// What a review restarted after a stop keeps from the job `data`: the
    /// files every round so far was asked to supply (so the restart's
    /// rounds still end) and the files passing rounds proved read. Nothing
    /// is supplied at once, and nothing this run failed on is credited;
    /// `for_change` drops it all for a new submission.
    pub(super) fn kept(data: &Value) -> Carry {
        let mut before = strs(&data["supplied_before"]);
        let asked = match data.get("supply_asked") {
            Some(a) => strs(a),
            None => strs(&data["supplied"]),
        };
        for f in asked {
            if !before.contains(&f) {
                before.push(f);
            }
        }
        let at = |k: &str| data[k].as_str().unwrap_or("").to_string();
        Carry {
            supply: Vec::new(),
            supplied_before: before,
            done: strs(&data["read_before"]),
            change: (at("base"), at("tip")),
        }
    }
}

/// The files of `files` (their diffs `sizes` bytes; `None` when git could
/// not show one, which never fits) that a brief of `brief` bytes can take
/// while it stays in `room` tokens, in order; a file that does not fit is
/// passed over for the ones after it. When not one fits, why.
pub(super) fn within(
    brief: u64,
    files: &[String],
    sizes: &[Option<u64>],
    room: u64,
) -> std::result::Result<Vec<String>, String> {
    let mut total = brief;
    let mut out = Vec::new();
    for (f, n) in files.iter().zip(sizes) {
        if let Some(n) = n
            && crate::context::tokens(total + n) <= room
        {
            total += n;
            out.push(f.clone());
        }
    }
    if !out.is_empty() {
        return Ok(out);
    }
    if sizes.iter().any(Option::is_none) {
        return Err("aiq could not measure the unread files' diff with git".to_string());
    }
    let all = brief + sizes.iter().flatten().sum::<u64>();
    Err(
        crate::context::too_big("the brief with the unread files' diff", all, room)
            .unwrap_or_else(|| "the unread files' diff does not fit the engine's context".into())
            .replace("the engine's context", "the reviewer's context"),
    )
}

/// The size of a review's next brief before its supplied diffs: the last
/// brief (`brief` bytes) less the diffs it showed whole (`shown`), which
/// the next round lists by name instead.
pub(super) fn base_of(brief: u64, shown: &[Option<u64>]) -> u64 {
    brief.saturating_sub(shown.iter().flatten().sum())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_restart_keeps_what_was_supplied_and_read_but_supplies_nothing() {
        let data = json!({"supplied_before": ["a"], "supply_asked": ["b", "a"],
            "supplied": ["b"], "read_before": ["c"], "base": "B", "tip": "T"});
        let k = Carry::kept(&data);
        assert!(k.supply.is_empty());
        assert_eq!(k.supplied_before, ["a", "b"]);
        assert_eq!(k.done, ["c"]);
        assert_eq!(k.change, ("B".to_string(), "T".to_string()));
        // A first run kept nothing to carry.
        let k = Carry::kept(&json!({"base": "B", "tip": "T"}));
        assert!(k.supplied_before.is_empty() && k.done.is_empty());
    }

    #[test]
    fn rounds_carry_what_was_read_and_end_once_nothing_new_is_supplied() {
        let first = json!({"unshown": ["a", "b", "c"], "base": "B", "tip": "T"});
        let next = next_round(&first, &names(&["b", "c"]), &names(&["a"])).unwrap();
        assert_eq!(next.supply, ["b", "c"]);
        assert_eq!(next.done, ["a"]);
        assert!(next.supplied_before.is_empty());
        assert_eq!(next.change, ("B".to_string(), "T".to_string()));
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

    #[test]
    fn a_file_asked_for_but_cut_never_counts_and_the_rounds_still_end() {
        // Round 2 was asked for a and b; only b was shown whole (a was cut)
        // and it passed having read b alone: a is not read, and a third
        // round asks for c only, never a again (it was asked for).
        let second = json!({"supplied": ["b"], "supply_asked": ["a", "b"]});
        let next = next_round(&second, &names(&["a", "c"]), &names(&["b"])).unwrap();
        assert_eq!(next.supply, ["c"]);
        assert_eq!(next.done, ["b"]);
        let third = json!({"supplied": ["c"], "supply_asked": ["c"],
            "supplied_before": ["a", "b"], "read_before": ["b"]});
        assert!(next_round(&third, &names(&["a"]), &[]).is_none());
    }

    #[test]
    fn two_files_that_each_fit_go_in_two_rounds_not_a_block() {
        // The last brief showed one 1.2 MB diff whole; the next round
        // drops it, so another 1.2 MB diff fits in a 1M context.
        let base = base_of(1_500_000, &[Some(1_200_000)]);
        assert_eq!(base, 300_000);
        assert_eq!(
            within(base, &names(&["b.cs"]), &[Some(1_200_000)], 850_000).unwrap(),
            ["b.cs"]
        );
        // A diff git could not show never fits; alone, it says so.
        let why = within(1, &names(&["x"]), &[None], 850_000).unwrap_err();
        assert!(why.contains("could not measure"), "{why}");
    }

    #[test]
    fn an_oversized_fallback_is_never_launched() {
        // A 380 KB brief and two unread diffs of 1.4 MB each against a 1M
        // context (2026-12-15's brief came to 2.8 MB): not one fits, so no
        // round starts, and the reason names the cause.
        let files = names(&["a.cs", "b.cs"]);
        let why = within(379_619, &files, &[Some(1_400_000); 2], 850_000).unwrap_err();
        assert!(
            why.starts_with("the brief with the unread files' diff (3.2 MB, about 1589810 tokens)"),
            "{why}"
        );
        assert!(why.contains("does not fit the reviewer's context"), "{why}");
        // Some fit: only those are supplied, in order, past one too big.
        let files = names(&["a.cs", "big.cs", "c.cs"]);
        let sizes = [Some(200_000), Some(2_000_000), Some(100_000)];
        let got = within(379_619, &files, &sizes, 850_000).unwrap();
        assert_eq!(got, ["a.cs", "c.cs"]);
        assert_eq!(within(1, &files, &[Some(1); 3], 850_000).unwrap(), files);
    }
}

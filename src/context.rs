//! Whether a brief fits the engine it goes to. An engine refuses a prompt
//! over its context at once, and says only that it exited: a review brief
//! of 2.8 MB was sent to a model with a 1M-token context and the issue
//! waited on the owner with "it wrote no verdict" (2026-12-15). So aiq
//! measures a brief before it starts an engine, for every kind of job.
//!
//! A brief may use the model's context (`context_tokens`, or
//! `context_tokens.<model>`) less `context_margin_tokens`: the engine's
//! own start-up (system prompt, tools, skills) and room for the worker to
//! work. Its tokens are counted at most, one per
//! [`crate::canary::BRIEF_BYTES_PER_TOKEN`] bytes.

use crate::config::Config;
use crate::error::Result;
use serde_json::Value;

/// The tokens a brief for `model` may use.
pub fn room(cfg: &Config, model: &str) -> Result<u64> {
    let key = format!("context_tokens.{model}");
    let context = match cfg.values.get(&key) {
        Some(_) if !model.is_empty() => cfg.num(&key)?,
        _ => cfg.num("context_tokens")?,
    };
    Ok(context.saturating_sub(cfg.num("context_margin_tokens")?))
}

/// A brief of `bytes`, in tokens counted at most.
pub fn tokens(bytes: u64) -> u64 {
    bytes.div_ceil(crate::canary::BRIEF_BYTES_PER_TOKEN)
}

/// `bytes` as people read them: `2.8 MB`, `380 KB`.
pub fn size(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    } else {
        format!("{} KB", bytes.div_ceil(1000))
    }
}

/// Why `what` (`bytes` long) does not fit in `room` tokens, or `None`
/// when it does.
pub fn too_big(what: &str, bytes: u64, room: u64) -> Option<String> {
    let t = tokens(bytes);
    (t > room).then(|| {
        format!(
            "{what} ({}, about {t} tokens) does not fit the engine's context ({room} tokens \
             for the brief: context_tokens less context_margin_tokens)",
            size(bytes)
        )
    })
}

/// Why the job of record `d` may not start its engine: its brief is
/// over the room `aiq` gave it (`brief_room`, set when it was started).
pub fn unfit(d: &Value) -> Option<String> {
    let room = u64::try_from(d["brief_room"].as_i64()?).ok()?;
    let bytes = std::fs::metadata(d["brief"].as_str()?).ok()?.len();
    too_big("its brief", bytes, room).map(|w| format!("{NOT_STARTED}{w}; nothing was sent"))
}

/// How the reason of a job whose engine was never started begins.
pub const NOT_STARTED: &str = "not started: ";

/// Whether a job that ended this way (`code`, `why`, the engine's last
/// result) could not take its brief: aiq never started the engine, or the
/// engine refused the prompt as too long. Such a job is no one's work to
/// charge: it is parked by [`sweep`] before any collector reads it.
pub fn refused(code: Option<i32>, why: &str, result: &Value) -> bool {
    (code.is_none() && why.starts_with(NOT_STARTED))
        || result["terminal_reason"] == "prompt_too_long"
}

/// Parks the issue of each job whose brief did not fit (state `unfit`),
/// whatever its kind, with the cause and not charged to the work. Run
/// before the sweeps that give up claims, so its claim is still the job's.
pub fn sweep(ait: &crate::ait::Ait, repo: &crate::config::Repo) -> Result<Vec<Value>> {
    use crate::db::Db;
    let c = crate::db::open()?;
    let mut st = c
        .prepare(
            "SELECT id, kind, COALESCE(issue, ''), COALESCE(json_extract(data, '$.why'), '')
             FROM jobs WHERE project = ?1 AND state = 'unfit' ORDER BY id",
        )
        .db()?;
    let jobs = st
        .query_map(rusqlite::params![repo.project], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    let mut rows = Vec::new();
    for (job, kind, issue, why) in jobs {
        rows.push(crate::isolate::park_unfit(
            ait, repo, &kind, job, &issue, &why,
        )?);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_room_is_the_models_context_less_the_margin() {
        let c = Config::from_text("").unwrap();
        assert_eq!(room(&c, "sonnet").unwrap(), 850_000);
        let c = Config::from_text(
            "context_tokens = 500000\ncontext_tokens.haiku = 200000\ncontext_margin_tokens = 50000\n",
        )
        .unwrap();
        assert_eq!(room(&c, "haiku").unwrap(), 150_000);
        assert_eq!(room(&c, "opus").unwrap(), 450_000);
        assert_eq!(room(&c, "").unwrap(), 450_000);
    }

    #[test]
    fn a_brief_over_its_room_names_its_size_and_the_room() {
        // The 2.8 MB brief of 2026-12-15 against a 1M context.
        let why = too_big("the brief", 2_791_399, 850_000).unwrap();
        assert!(
            why.starts_with("the brief (2.8 MB, about 1395700 tokens)"),
            "{why}"
        );
        assert!(why.contains("850000 tokens for the brief"), "{why}");
        assert!(too_big("the brief", 379_619, 850_000).is_none());
        assert_eq!(size(379_619), "380 KB");
    }

    #[test]
    fn a_brief_over_its_room_never_starts_the_engine() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("aiq-unfit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let brief = dir.join("brief.md");
        std::fs::write(&brief, "x".repeat(3000)).unwrap();
        let d = |room: i64| json!({"brief": brief.to_string_lossy(), "brief_room": room});
        let over = unfit(&d(1000));
        let fits = unfit(&d(2000));
        let old = unfit(&json!({"brief": brief.to_string_lossy()}));
        let _ = std::fs::remove_dir_all(&dir);
        let over = over.unwrap();
        assert!(
            over.starts_with("not started: its brief (3 KB, about 1500 tokens)"),
            "{over}"
        );
        assert!(fits.is_none() && old.is_none());
    }
}

//! The model a Codex session really ran, read from Codex's own session
//! file. `codex exec --json` never names the model, and a project that
//! lets Codex pick its default model (`tier.deep = codex:default`, no
//! `--model`) left aiq pricing a job by the word "default", which stays
//! on the old rate when Codex changes its default (2026-12-16).
//!
//! Codex writes each session to
//! `<CODEX_HOME>/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl`,
//! and its `turn_context` line names the model. `CODEX_HOME` defaults to
//! `.codex` in the user's home folder. Anything missing or unreadable
//! gives `None`: the job is then priced by its own model, as before.

use serde_json::Value;
use std::io::BufRead;
use std::path::{Path, PathBuf};

/// Day folders looked through, newest first, for a thread id that does
/// not carry its start time.
const WALK_DAYS: usize = 62;

/// The model Codex recorded for the session `id`, if its file is found.
pub fn model(id: &str) -> Option<String> {
    model_in(&home()?.join("sessions"), id)
}

fn home() -> Option<PathBuf> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    if let Some(h) = var("CODEX_HOME") {
        return Some(PathBuf::from(h));
    }
    var("USERPROFILE")
        .or_else(|| var("HOME"))
        .map(|h| PathBuf::from(h).join(".codex"))
}

/// [`model`] in the sessions folder `sessions`.
pub fn model_in(sessions: &Path, id: &str) -> Option<String> {
    // A thread id is a plain token; anything else names no file.
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    // The folder is the local date: the UTC day a UUIDv7 id started on
    // and its neighbours first, then the newest days.
    let likely: Vec<PathBuf> = started_day(id)
        .map(|day| {
            (day - 1..=day + 1)
                .rev()
                .map(|d| {
                    let (y, m, dd) = civil(d);
                    sessions
                        .join(format!("{y:04}"))
                        .join(format!("{m:02}"))
                        .join(format!("{dd:02}"))
                })
                .collect()
        })
        .unwrap_or_default();
    let suffix = format!("-{id}.jsonl");
    let find = |days: &[PathBuf]| {
        days.iter()
            .filter_map(|d| std::fs::read_dir(d).ok())
            .flat_map(|r| r.filter_map(|e| e.ok()))
            .find(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                n.starts_with("rollout-") && n.ends_with(&suffix)
            })
    };
    find(&likely)
        .or_else(|| find(&newest_days(sessions)))
        .and_then(|e| model_of_file(&e.path()))
}

/// The last `turn_context` model in a session file: a resumed session
/// can have run on another model before, and the job is priced at the
/// model of its latest turn.
fn model_of_file(path: &Path) -> Option<String> {
    let f = std::fs::File::open(path).ok()?;
    std::io::BufReader::new(f)
        .lines()
        .map_while(|l| l.ok())
        .filter(|l| l.contains("\"turn_context\""))
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(|v| v["type"] == "turn_context")
        .filter_map(|v| {
            v["payload"]["model"]
                .as_str()
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(str::to_string)
        })
        .last()
}

/// The UTC day (days since 1970-01-01) a UUIDv7 thread id was started on.
fn started_day(id: &str) -> Option<i64> {
    let hex: String = id.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 || hex.as_bytes().get(12) != Some(&b'7') {
        return None;
    }
    let ms = i64::from_str_radix(hex.get(..12)?, 16).ok()?;
    Some(ms.div_euclid(86_400_000))
}

/// Year, month and day of a day count since 1970-01-01 (proleptic
/// Gregorian).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Up to [`WALK_DAYS`] day folders, newest first.
fn newest_days(sessions: &Path) -> Vec<PathBuf> {
    let sorted = |p: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(p)
            .map(|r| {
                r.filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v.reverse();
        v
    };
    sorted(sessions)
        .iter()
        .flat_map(|y| sorted(y))
        .flat_map(|m| sorted(&m))
        .take(WALK_DAYS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("aiq-codex-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn session(sessions: &Path, day: &str, id: &str, model: &str) {
        let d = sessions.join(day);
        std::fs::create_dir_all(&d).unwrap();
        let lines = [
            format!(r#"{{"type":"session_meta","payload":{{"id":"{id}"}}}}"#),
            r#"{"type":"turn_context","payload":{"model":"gpt-earlier","cwd":"x"}}"#.to_string(),
            format!(r#"{{"type":"turn_context","payload":{{"model":"{model}","cwd":"x"}}}}"#),
            r#"{"type":"token_usage_record","payload":{"model":"other"}}"#.to_string(),
        ];
        std::fs::write(
            d.join(format!("rollout-2026-12-16T15-11-05-{id}.jsonl")),
            lines.join("\n"),
        )
        .unwrap();
    }

    #[test]
    fn a_uuid7_session_is_found_in_its_start_day_folder() {
        let s = dir("v7");
        // 0x01a27efa55ef ms is 2026-12-16 13:11 UTC.
        let id = "01a27efa-55ef-7972-81b5-221398d9da32";
        assert_eq!(started_day(id).map(civil), Some((2026, 12, 16)));
        session(&s, "2026/12/16", id, "gpt-test");
        assert_eq!(model_in(&s, id).as_deref(), Some("gpt-test"));
        // A local date one day off is still found.
        let s2 = dir("v7next");
        session(&s2, "2026/12/17", id, "gpt-next");
        assert_eq!(model_in(&s2, id).as_deref(), Some("gpt-next"));
        let _ = std::fs::remove_dir_all(&s);
        let _ = std::fs::remove_dir_all(&s2);
    }

    #[test]
    fn another_id_is_found_by_walking_the_newest_days() {
        let s = dir("walk");
        session(&s, "2026/01/02", "t-1", "gpt-walk");
        session(&s, "2026/01/03", "t-2", "gpt-other");
        assert_eq!(model_in(&s, "t-1").as_deref(), Some("gpt-walk"));
        let _ = std::fs::remove_dir_all(&s);
    }

    #[test]
    fn nothing_known_is_none() {
        let s = dir("none");
        assert_eq!(model_in(&s.join("missing"), "t-1"), None);
        assert_eq!(model_in(&s, "t-1"), None);
        assert_eq!(model_in(&s, "../x"), None);
        let d = s.join("2026/01/02");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("rollout-x-t-9.jsonl"),
            "{\"type\":\"session_meta\"}\n",
        )
        .unwrap();
        assert_eq!(model_in(&s, "t-9"), None);
        let _ = std::fs::remove_dir_all(&s);
    }
}

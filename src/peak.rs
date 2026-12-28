//! When no new worker starts (design §5, §9 item 2; slice S6): `aiq pause`
//! (until `aiq resume`) and the `peak_hours` window. Running jobs finish;
//! integration, which calls no model, keeps going.
//!
//! `peak_hours` is local time: one or more windows separated by `;`, each
//! `HH:MM-HH:MM` with optional days (`Mon-Fri`, `Sat,Sun`), for example
//! `14:00-20:00 Mon-Fri`. A window may cross midnight; `24:00` ends a day.
//! A worker whose time limit would run into a window is not started either.
//! Off when unset (the owner's default).

use crate::config::{Config, Repo};
use crate::db;
use crate::error::{AiqError, Result};
use crate::events::{self, now_i64};
use crate::output::Output;
use serde_json::json;

const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// One window: minutes of the day `[from, to)` (to may be past 1440 when it
/// crosses midnight) on the listed weekdays (0 = Monday).
#[derive(Debug, PartialEq)]
struct Window {
    from: i64,
    to: i64,
    days: [bool; 7],
}

fn hm(s: &str) -> Option<i64> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    ((0..=24).contains(&h) && (0..60).contains(&m) && h * 60 + m <= 1440).then_some(h * 60 + m)
}

fn day(s: &str) -> Option<usize> {
    let s = s.trim().to_lowercase();
    DAYS.iter().position(|d| s.starts_with(d) && s.len() >= 3)
}

fn days(s: &str) -> Option<[bool; 7]> {
    let mut out = [false; 7];
    for part in s.split(',') {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (day(a)?, day(b)?);
                let mut d = a;
                loop {
                    out[d] = true;
                    if d == b {
                        break;
                    }
                    d = (d + 1) % 7;
                }
            }
            None => out[day(part)?] = true,
        }
    }
    Some(out)
}

/// Why `spec` is not a valid `peak_hours` value, if it is not.
pub fn check(spec: &str) -> std::result::Result<(), String> {
    parse(spec).map(|_| ())
}

fn parse(spec: &str) -> std::result::Result<Vec<Window>, String> {
    let mut out = Vec::new();
    for w in spec.split(';').map(str::trim).filter(|w| !w.is_empty()) {
        let bad = || format!("peak_hours: '{w}' is not HH:MM-HH:MM [Mon-Fri]");
        let (time, d) = w.split_once(' ').unwrap_or((w, ""));
        let (a, b) = time.split_once('-').ok_or_else(bad)?;
        let (from, to) = (hm(a).ok_or_else(bad)?, hm(b).ok_or_else(bad)?);
        let days = if d.trim().is_empty() {
            [true; 7]
        } else {
            days(d).ok_or_else(bad)?
        };
        let to = if to <= from { to + 1440 } else { to };
        out.push(Window { from, to, days });
    }
    Ok(out)
}

/// Is local minute `t` (minutes since the epoch, local time) in a window?
fn inside(ws: &[Window], t: i64) -> bool {
    let day_n = t.div_euclid(1440);
    let minute = t.rem_euclid(1440);
    ws.iter().any(|w| {
        // A window started today, or one started yesterday that crosses midnight.
        [(0, minute), (1, minute + 1440)].iter().any(|&(back, m)| {
            let weekday = (day_n - back + 3).rem_euclid(7) as usize; // 1970-01-01 was a Thursday
            w.days[weekday] && m >= w.from && m < w.to
        })
    })
}

/// The local time's offset from UTC in minutes: `AIQ_UTC_OFFSET` (minutes,
/// or `+HH:MM`) if set, else asked of the system once an hour.
fn offset(repo: &Repo) -> Result<i64> {
    if let Ok(v) = std::env::var("AIQ_UTC_OFFSET") {
        return parse_offset(&v)
            .ok_or_else(|| AiqError::config(format!("AIQ_UTC_OFFSET '{v}' is not +HH:MM")));
    }
    let c = db::open()?;
    let kept = db::kv_get(&c, &repo.project, "utc_offset")?.and_then(|v| {
        let (at, off) = v.split_once(' ')?;
        Some((at.parse::<i64>().ok()?, parse_offset(off)?))
    });
    // Windows reads the offset in-process, so it is read every time;
    // elsewhere `date` is a process launch, kept for an hour.
    if let Some((at, off)) = kept
        && !cfg!(windows)
        && now_i64() - at < 3_600_000
    {
        return Ok(off);
    }
    let (text, why) = local_offset();
    let Some(off) = parse_offset(&text) else {
        if let Some((_, off)) = kept {
            return Ok(off);
        }
        return Err(
            AiqError::config(format!("could not read the local time zone: {why}"))
                .next("set AIQ_UTC_OFFSET (for example +01:00) for aiq run"),
        );
    };
    db::kv_set(
        &c,
        &repo.project,
        "utc_offset",
        &format!("{} {text}", now_i64()),
    )?;
    Ok(off)
}

/// The OS's UTC offset now as `+HH:MM` (or `+HHMM`), and why when it
/// could not be read. Windows asks the OS inside aiq; elsewhere `date`,
/// bounded, because `time`'s own lookup is restricted on Unix.
pub(crate) fn local_offset() -> (String, String) {
    #[cfg(windows)]
    {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        match crate::probe::bounded(crate::probe::Kind::Offset, deadline, || {
            crate::win::utc_offset_minutes().ok()
        }) {
            Some(m) => (m.to_string(), String::new()),
            None => (
                String::new(),
                "Windows refused it or took more than 5 seconds".into(),
            ),
        }
    }
    #[cfg(not(windows))]
    {
        let mut cmd = std::process::Command::new("date");
        cmd.arg("+%z");
        let Ok(scratch) = crate::home::dir().map(|h| h.join("tmp")) else {
            return (String::new(), "aiq's home cannot be found".into());
        };
        match crate::proc::output_within(cmd, Some(std::time::Duration::from_secs(10)), &scratch) {
            Ok(Some(o)) => {
                let t = String::from_utf8_lossy(&o.stdout).trim().to_string();
                let why = format!("it said '{t}'");
                (t, why)
            }
            Ok(None) => (String::new(), "it took more than 10 seconds".into()),
            Err(e) => (String::new(), e.message),
        }
    }
}

fn parse_offset(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Ok(n) = s.parse::<i64>()
        && s.trim_start_matches(['+', '-']).len() <= 3
    {
        return Some(n);
    }
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => return None,
    };
    let digits: String = rest.chars().filter(char::is_ascii_digit).collect();
    if digits.len() != 4 {
        return None;
    }
    let h: i64 = digits[..2].parse().ok()?;
    let m: i64 = digits[2..].parse().ok()?;
    Some(sign * (h * 60 + m))
}

/// Why no worker of `minutes` time limit may start now, if one may not.
pub fn hold(repo: &Repo, cfg: &Config, minutes: u64) -> Result<Option<String>> {
    let c = db::open()?;
    if let Some(why) = db::kv_get(&c, &repo.project, "paused")?.filter(|p| !p.is_empty()) {
        return Ok(Some(format!("paused: {why}")));
    }
    let Some(spec) = cfg
        .values
        .get("peak_hours")
        .filter(|s| !s.trim().is_empty())
    else {
        return Ok(None);
    };
    let ws = parse(spec).map_err(AiqError::config)?;
    let now = now_i64().div_euclid(60_000) + offset(repo)?;
    let span = i64::try_from(minutes.min(7 * 1440)).unwrap_or(0);
    if inside(&ws, now) {
        return Ok(Some(format!("peak hours ({spec})")));
    }
    if (1..=span).any(|m| inside(&ws, now + m)) {
        return Ok(Some(format!(
            "peak hours ({spec}) begin within its {minutes}-minute time limit"
        )));
    }
    Ok(None)
}

/// `aiq pause [--reason r]` and `aiq resume`.
pub fn cmd_pause(repo: &Repo, pause: bool, reason: Option<&str>) -> Result<Output> {
    let c = db::open()?;
    let why = if pause {
        reason.unwrap_or("by the owner").to_string()
    } else {
        String::new()
    };
    db::kv_set(&c, &repo.project, "paused", &why)?;
    if !pause {
        crate::breaker::close(repo)?;
        crate::account::test_now()?;
    }
    events::append(
        repo,
        None,
        "setting",
        if pause { "paused" } else { "resumed" },
        json!({"setting": "paused", "reason": why}),
    )?;
    let text = if pause {
        format!(
            "{}: no new worker starts until aiq resume ({why})",
            repo.project
        )
    } else {
        format!("{}: workers start again", repo.project)
    };
    Ok(Output::new(
        json!({"project": repo.project, "paused": pause, "reason": why}),
        text,
    ))
}

/// The pause reason, if the project is paused.
pub fn paused(repo: &Repo) -> Result<Option<String>> {
    let c = db::open()?;
    if let Some(r) = db::kv_get(&c, &repo.project, "project_paused")?.filter(|p| !p.is_empty()) {
        return Ok(Some(format!(
            "the whole project is paused ({r}); aiq project resume {} serves it again",
            repo.project
        )));
    }
    Ok(db::kv_get(&c, &repo.project, "paused")?.filter(|p| !p.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Minutes since the epoch, local, for a weekday (0 = Monday) and time:
    // 1970-01-05 was a Monday, day 4.
    fn at(weekday: i64, h: i64, m: i64) -> i64 {
        (4 + weekday) * 1440 + h * 60 + m
    }

    #[test]
    fn windows() {
        let w = parse("14:00-20:00 Mon-Fri").unwrap();
        assert!(inside(&w, at(0, 14, 0)));
        assert!(!inside(&w, at(0, 20, 0)));
        assert!(!inside(&w, at(5, 15, 0)));
        let night = parse("22:00-02:00 Fri").unwrap();
        assert!(inside(&night, at(4, 23, 0)));
        assert!(inside(&night, at(5, 1, 59)));
        assert!(!inside(&night, at(6, 1, 0)));
        let all = parse("00:00-24:00").unwrap();
        assert!(inside(&all, at(6, 23, 59)));
        assert!(parse("2pm-8pm").is_err());
        assert_eq!(parse_offset("+01:00"), Some(60));
        assert_eq!(parse_offset("-0800"), Some(-480));
        assert_eq!(parse_offset("-480"), Some(-480));
    }
}

//! Over time charts shared by the dashboard's pages: the buckets a window
//! is cut into and the values folded into them, so every chart says what
//! time each value covers.

use crate::measures::{DAY, HOUR};
use serde_json::{Value, json};

const MINUTE: i64 = 60_000;
pub const WEEK: i64 = 7 * DAY;
/// The first Monday after 1970-01-01, a Thursday: weeks start on Mondays.
const MONDAY: i64 = 4 * DAY;

/// The bucket for a window of `span` ms: hours up to two days (one bar per
/// day of a 24 h window would say nothing), UTC days up to 120 days, else
/// weeks.
pub fn step_for(span: i64) -> i64 {
    if span <= 2 * DAY {
        HOUR
    } else if span <= 120 * DAY {
        DAY
    } else {
        WEEK
    }
}

/// A finer bucket for frequent samples (machines): 15 minutes for a day,
/// hours for a week, six hours for 42 days, days for 170, weeks beyond, so
/// a chart has at most ~170 bars for its first three years.
pub fn fine_step_for(span: i64) -> i64 {
    if span <= DAY {
        15 * MINUTE
    } else if span <= 7 * DAY {
        HOUR
    } else if span <= 42 * DAY {
        6 * HOUR
    } else if span <= 170 * DAY {
        DAY
    } else {
        WEEK
    }
}

/// What a bucket of `step` ms is called.
pub fn per(step: i64) -> &'static str {
    if step < DAY {
        "hour"
    } else if step < WEEK {
        "day (UTC)"
    } else {
        "week"
    }
}

/// The bucket edges of `from..to`: the window's own ends, and every
/// multiple of `step` (UTC-aligned, weeks from Monday) strictly inside them. The first and
/// last buckets may be partial; none is empty.
pub fn edges(from: i64, to: i64, step: i64) -> Vec<i64> {
    let mut e = vec![from];
    if step > 0 {
        let base = if step == WEEK { MONDAY } else { 0 };
        let mut t = ((from - base).div_euclid(step) + 1) * step + base;
        while t < to {
            e.push(t);
            t += step;
        }
    }
    e.push(to.max(from + 1));
    e
}

/// How a bucket's points become its value.
#[derive(Clone, Copy)]
pub enum Fold {
    /// A total: a bucket with no points is a real zero.
    Sum,
    /// The highest reading: a bucket with no points was not measured.
    Max,
}

/// One value per bucket of `edges` from timed points (`at`, value); a
/// point at the window's end counts in the last bucket.
pub fn fold(edges: &[i64], points: &[(i64, Option<f64>)], how: Fold) -> Vec<Value> {
    let last = edges.len().saturating_sub(2);
    (0..edges.len().saturating_sub(1))
        .map(|i| {
            let (a, b) = (edges[i], edges[i + 1]);
            let vs: Vec<f64> = points
                .iter()
                .filter(|(t, _)| *t >= a && (*t < b || (i == last && *t == b)))
                .filter_map(|(_, v)| *v)
                .collect();
            match how {
                Fold::Sum => json!((vs.iter().sum::<f64>() * 10.0).round() / 10.0 + 0.0),
                Fold::Max => vs
                    .iter()
                    .copied()
                    .reduce(f64::max)
                    .map_or(Value::Null, |m| json!((m * 10.0).round() / 10.0)),
            }
        })
        .collect()
}

/// A chart's frame: its window, its bucket edges, whether its buckets are
/// UTC days (labelled as dates, in UTC), and its series.
pub fn frame(edges: &[i64], step: i64, series: Vec<Value>) -> Value {
    json!({
        "from_ms": edges.first(), "to_ms": edges.last(), "step_ms": step,
        "edges_ms": edges, "utc_days": step >= DAY, "series": series,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edges_clip_the_window_and_never_leave_an_empty_bucket() {
        // 10:37 the day before to 10:37: 25 buckets, the ends partial.
        let (from, to) = (10 * HOUR + 37 * MINUTE, DAY + 10 * HOUR + 37 * MINUTE);
        let e = edges(from, to, HOUR);
        assert_eq!(e.len(), 26);
        assert_eq!((e[0], e[1]), (from, 11 * HOUR));
        assert_eq!((e[24], e[25]), (DAY + 10 * HOUR, to));
        // Exactly on the hour: no one-millisecond bucket at the end.
        let e = edges(0, DAY, HOUR);
        assert_eq!(e.len(), 25);
        assert_eq!(e[24], DAY);
        assert!(e.windows(2).all(|w| w[1] > w[0]));
    }

    #[test]
    fn sums_keep_real_zeros_and_peaks_leave_gaps() {
        let e = edges(0, 3 * HOUR, HOUR);
        let p = [
            (10, Some(2.0)),
            (20, Some(3.0)),
            (3 * HOUR, Some(7.0)),
            (HOUR + 5, None),
        ];
        assert_eq!(
            fold(&e, &p, Fold::Sum),
            vec![json!(5.0), json!(0.0), json!(7.0)]
        );
        assert_eq!(
            fold(&e, &p, Fold::Max),
            vec![json!(3.0), Value::Null, json!(7.0)]
        );
    }

    #[test]
    fn buckets_follow_the_window_length() {
        assert_eq!(step_for(DAY), HOUR);
        assert_eq!(step_for(7 * DAY), DAY);
        assert_eq!(fine_step_for(DAY), 15 * MINUTE);
        assert!((30 * DAY) / fine_step_for(30 * DAY) <= 170);
        assert_eq!(step_for(120 * DAY), DAY);
        assert_eq!(step_for(400 * DAY), WEEK);
        assert_eq!(fine_step_for(100 * DAY), DAY);
        assert_eq!(fine_step_for(400 * DAY), WEEK);
        // 1970-01-05 was a Monday.
        let e = edges(DAY, 20 * DAY, WEEK);
        assert_eq!(e, vec![DAY, 4 * DAY, 11 * DAY, 18 * DAY, 20 * DAY]);
    }
}

//! The "All settings" rows of the settings page: every key with its
//! default, the config file's value, the dashboard's value (and when it
//! ends) and the value in force, from one loaded config.

use crate::config::Config;
use crate::settings::{self, Edit, Setting};
use serde_json::{Value, json};

fn row(s: &Setting, key: &str, cfg: &Config) -> Value {
    let dash = cfg.dashboard.get(key);
    let default = (!s.default.is_empty()).then_some(s.default);
    json!({
        "key": key,
        "group": s.group,
        "kind": settings::kind_name(s.kind),
        "choices": match s.kind { settings::Kind::Choice(w) => json!(w), _ => Value::Null },
        "help": s.help,
        "default": default,
        "file": cfg.file_values.get(key),
        "dashboard": dash.map(|o| &o.value),
        "until_ms": dash.and_then(|o| o.until),
        "value": cfg.values.get(key).map(String::as_str).or(default),
        "edit": settings::edit_name(s.edit),
        "timed": s.edit == Edit::Live || s.edit == Edit::Local,
        "lan": s.edit == Edit::Live,
    })
}

/// Every key the page shows: the table's (not the unused ones), then
/// family keys the file or the dashboard set that the table lacks.
pub fn rows(cfg: &Config) -> Vec<Value> {
    let mut out: Vec<Value> = settings::ALL
        .iter()
        .filter(|s| s.edit != Edit::Unused)
        .map(|s| row(s, s.key, cfg))
        .collect();
    for key in cfg.values.keys() {
        if settings::ALL.iter().any(|s| s.key == key) {
            continue;
        }
        if let Some(s) = settings::find(key) {
            out.push(row(&s, key, cfg));
        }
    }
    out
}

/// The keys the dashboard has changed now, for the Bridge's reminder:
/// `[{key, value, until_ms}]`.
pub fn changed(cfg: &Config) -> Value {
    let mut v: Vec<Value> = cfg
        .dashboard
        .iter()
        .map(|(k, o)| json!({"key": k, "value": o.value, "until_ms": o.until}))
        .collect();
    // A machine-wide cap is set outside any config file; a forgotten one
    // holds every project, so it is listed with them.
    if let Ok(Some(n)) = crate::project::machine_cap() {
        v.push(
            json!({"key": "machine-wide workers cap", "value": n.to_string(), "until_ms": null}),
        );
    }
    Value::from(v)
}

#[cfg(test)]
mod tests {
    #[test]
    fn rows_show_each_layer() {
        let c = crate::config::Config::from_text("review_diff_lines = 900\npack.build.APP = p\n")
            .unwrap();
        let rows = super::rows(&c);
        let r = |k: &str| rows.iter().find(|r| r["key"] == k).unwrap().clone();
        assert_eq!(r("review_diff_lines")["default"], "800");
        assert_eq!(r("review_diff_lines")["file"], "900");
        assert_eq!(r("review_diff_lines")["value"], "900");
        assert_eq!(r("pack.build.APP")["edit"], "local");
        assert!(r("gate")["value"].is_null());
        assert!(!rows.iter().any(|r| r["key"] == "burst_max"));
    }
}

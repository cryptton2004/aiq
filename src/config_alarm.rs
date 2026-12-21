//! The standing `config` item: a config `aiq run` cannot read, or a value
//! that does not fit the rest ([`crate::settings::fits`]).

use crate::config::{Config, Repo};
use serde_json::json;

/// Sets the config item (empty clears it); a new message is an event.
pub fn set(repo: &Repo, msg: &str) {
    if let Ok(c) = crate::db::open() {
        let was = crate::db::kv_get(&c, &repo.project, crate::tick::CONFIG_ALARM)
            .ok()
            .flatten()
            .unwrap_or_default();
        if was != msg {
            let _ = crate::db::kv_set(&c, &repo.project, crate::tick::CONFIG_ALARM, msg);
            if !msg.is_empty() {
                let _ =
                    crate::events::append(repo, None, "config", "refused", json!({"reason": msg}));
            }
        }
    }
}

/// For a config that read: a value that does not fit the rest
/// (`settings::fits`) stays in force, said once as the config item rather
/// than by every job it stops; none clears the item.
pub fn fit(repo: &Repo, cfg: &Config) {
    let misfits = crate::settings::misfits(&cfg.values);
    if misfits.is_empty() {
        set(repo, "");
    } else {
        set(
            repo,
            &format!(
                "a setting does not fit the rest of the config: {}; jobs that need it \
                 cannot start. NEXT: change it in Project settings > All settings or in \
                 the config file",
                misfits.join("; ")
            ),
        );
    }
}
